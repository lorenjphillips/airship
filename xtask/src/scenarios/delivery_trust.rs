use super::paste_recovery::{joined, received};
use super::*;

fn counter(directory: &Path, name: &str) -> io::Result<usize> {
    match fs::read_to_string(directory.join(name)) {
        Ok(text) => Ok(text.lines().count()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error),
    }
}

fn no_input(directory: &Path) -> io::Result<()> {
    require(
        received(directory)?.is_empty()
            && counter(directory, "stub-paste.jsonl")? == 0
            && counter(directory, "stub-enter.jsonl")? == 0,
        "trust recovery attempted queued input before confirmation",
    )
}

pub(super) fn delivered(
    executable: &Path,
    unit: &str,
    accepted: &Value,
    text: &str,
) -> io::Result<Value> {
    let row = wait(|| {
        cli(executable, &["tick", "--fast"])?;
        let queue = cli(executable, &["queue", "ls", unit])?;
        Ok(queue["messages"]
            .as_array()
            .and_then(|messages| {
                messages
                    .iter()
                    .find(|row| row["id"] == accepted["message_id"] && row["status"] == "delivered")
            })
            .cloned())
    })?;
    let transcript = wait(|| {
        let page = complete_transcript(executable, unit)?;
        Ok(page["events"]
            .as_array()
            .is_some_and(|events| {
                joined(
                    events,
                    &row["native_event_id"],
                    text,
                    text.strip_prefix("@reply ").unwrap_or_default(),
                )
            })
            .then_some(page))
    })?;
    require(
        row["operation"] == accepted["operation_id"]
            && row["session_id"].is_string()
            && transcript["session_id"] == row["session_id"]
            && row["native_event_id"].is_string()
            && transcript["events"].as_array().is_some_and(|events| {
                joined(
                    events,
                    &row["native_event_id"],
                    text,
                    text.strip_prefix("@reply ").unwrap_or_default(),
                )
            }),
        format!(
            "original accepted message lacks joined native receipt and ordered public reply: {row} {transcript}"
        ),
    )?;
    Ok(row)
}

pub(super) fn run(
    root: &Path,
    executable: &Path,
    daemon: &mut Option<OwnedChild>,
) -> io::Result<()> {
    let fake = executable
        .parent()
        .ok_or_else(|| io::Error::other("binary directory"))?
        .join("airship-fake-runtime");
    let only_header =
        std::env::var("AIRSHIP_DELIVERY_CASE").ok().as_deref() == Some("idle-trust-codex-header");
    let selection = std::env::var("AIRSHIP_DELIVERY_CASE").unwrap_or_default();
    for runtime in ["claude", "codex"] {
        for mode in [
            "deferred-enabled",
            "deferred-disabled",
            "header-enabled",
            "header-disabled",
            "recover",
            "reject",
            "login",
            "navigate",
            "navigate-same",
        ] {
            if only_header && (runtime != "codex" || mode != "header-disabled") {
                continue;
            }
            if selection.ends_with("navigation")
                && (mode != "navigate" || selection.contains("codex") && runtime != "codex")
            {
                continue;
            }
            if selection.ends_with("same-call") && mode != "navigate-same" {
                continue;
            }
            let name = format!("idle-trust-{runtime}-{mode}");
            let directory = root.join(&name);
            let workspace = root.join(format!("{name}-workspace"));
            fs::create_dir_all(&workspace)?;
            let shim = root.join("bin").join(runtime);
            let saved = fs::read(&shim)?;
            let navigating = mode.starts_with("navigate");
            let header = mode.starts_with("header") || mode == "recover" || navigating;
            let hooks = if mode.ends_with("enabled") {
                ""
            } else {
                "--hooks-disabled --session-record-disabled"
            };
            let launch = |startup: bool| -> io::Result<()> {
                fs::write(
                    &shim,
                    format!(
                        "#!/bin/sh\nAIRSHIP_STUB_UNIT_DIR={} exec {} _stub-tui --emulate {runtime} --session-on-input {hooks} {} {} \"$@\"\n",
                        quote(&directory),
                        quote(&fake),
                        if !startup {
                            ""
                        } else if mode == "login" {
                            "--startup-login"
                        } else {
                            "--startup-trust"
                        },
                        if startup && navigating {
                            "--header-on-navigation"
                        } else if startup && header {
                            "--header-on-trust"
                        } else {
                            ""
                        }
                    ),
                )?;
                fs::set_permissions(&shim, fs::Permissions::from_mode(0o700))
            };
            launch(true)?;
            let rollouts = || -> io::Result<Vec<PathBuf>> {
                let mut files = match fs::read_dir(root.join("home/.codex/sessions")) {
                    Ok(entries) => entries
                        .map(|entry| entry.map(|entry| entry.path()))
                        .collect::<io::Result<Vec<_>>>()?,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => vec![],
                    Err(error) => return Err(error),
                };
                files.sort();
                Ok(files)
            };
            let before_files = rollouts()?;
            cli(
                executable,
                &[
                    "start",
                    &name,
                    "--idle",
                    "--runtime",
                    runtime,
                    "--cwd",
                    workspace
                        .to_str()
                        .ok_or_else(|| io::Error::other("workspace"))?,
                ],
            )?;
            let shown = wait(|| {
                let shown = cli(executable, &["show", &name])?;
                Ok((shown["unit"]["blocked"]["kind"]
                    == if mode == "login" { "login" } else { "trust" })
                .then_some(shown))
            })?;
            let unit = shown["unit"]["unit_id"]
                .as_str()
                .ok_or_else(|| io::Error::other("unit identity"))?;
            require(
                shown["unit"]["activity"] == "needs_you"
                    && shown["unit"]["observation_complete"] == false
                    && (runtime != "codex" || shown["unit"]["session_id"].is_null()),
                "idle trust fabricated readiness or conversation identity",
            )?;
            no_input(&directory)?;
            let absent = || -> io::Result<()> {
                if runtime == "claude" {
                    let session = shown["unit"]["session_id"]
                        .as_str()
                        .ok_or_else(|| io::Error::other("assigned session"))?;
                    let project =
                        airship_engine::runtimes::claude::session::project_key(&workspace)
                            .ok_or_else(|| io::Error::other("project key"))?;
                    require(
                        !root
                            .join("home/.claude/projects")
                            .join(project)
                            .join(format!("{session}.jsonl"))
                            .exists(),
                        "assigned native transcript created before startup recovery",
                    )?;
                } else {
                    require(
                        rollouts()? == before_files,
                        "native rollout created before startup recovery",
                    )?;
                }
                let page = cli(executable, &["transcript", unit])?;
                require(
                    page["events"].as_array().is_some_and(Vec::is_empty)
                        && matches!(
                            page["reason"].as_str(),
                            Some("session_unknown" | "transcript_missing")
                        ),
                    "startup recovery fabricated public transcript",
                )
            };
            absent()?;
            let text = format!("@reply first {runtime} {mode} reply");
            let accepted = cli(executable, &["send", unit, "--text", &text, "--queue"])?;
            require(
                accepted["result"] == "queued"
                    && accepted["operation_id"].is_string()
                    && accepted["message_id"].is_string(),
                "idle trust input not durably accepted",
            )?;
            restart_fixture_service(root, executable, daemon)?;
            absent()?;
            no_input(&directory)?;
            let queue = cli(executable, &["queue", "ls", unit])?;
            require(
                queue["messages"][0]["id"] == accepted["message_id"]
                    && queue["messages"][0]["status"] == "pending",
                "blocked queue changed across service restart",
            )?;
            let dialog = cli(executable, &["dialog", unit])?;
            let fingerprint = dialog["blocked"]["fingerprint"]
                .as_str()
                .ok_or_else(|| io::Error::other("trust fingerprint"))?;
            let choice = if (runtime == "claude") != (mode == "reject") {
                "2"
            } else {
                "1"
            };
            let args = [
                "dialog",
                unit,
                "--choose",
                choice,
                "--fingerprint",
                fingerprint,
                "--operator",
            ];
            if mode == "login" {
                require(
                    envelope(
                        executable,
                        &["wait", unit, "--until", "ready", "--timeout", "0"],
                    )?["ok"]
                        == false,
                    "login screen passed native readiness",
                )?;
                fs::write(
                    directory.join("login-complete"),
                    b"synthetic provider completed",
                )?;
            } else if header {
                let output = directory.join("choice.stdout");
                let mut command = Command::new(executable);
                command
                    .args(args)
                    .arg("--json")
                    .stdin(Stdio::null())
                    .stdout(fs::File::create(&output)?)
                    .stderr(fs::File::create(directory.join("choice.stderr"))?);
                let mut child = OwnedChild::spawn(&mut command)?;
                wait(|| {
                    let db = rusqlite::Connection::open_with_flags(
                        root.join("home/.airship/state/control.sqlite3"),
                        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                    )
                    .map_err(io::Error::other)?;
                    let bound:bool = db.query_row("SELECT EXISTS(SELECT 1 FROM unit_session_bindings b JOIN units u ON u.launch_id=b.launch AND u.session_id=b.session WHERE u.id=?1)",[unit],|row|row.get(0)).map_err(io::Error::other)?;
                    Ok(bound.then_some(()))
                })?;
                no_input(&directory)?;
                require(
                    counter(&directory, "stub-trust-keys.jsonl")? == usize::from(!navigating),
                    "trust key repeated before binding",
                )?;
                if mode == "navigate" {
                    require(
                        !child.wait(Duration::from_secs(10))?.success(),
                        "held navigation reported a receipt before rendering",
                    )?;
                    restart_fixture_service(root, executable, daemon)?;
                    let refused = envelope(executable, &args)?;
                    require(
                        refused["ok"] == false && refused["error"]["code"] == "dialog_unconfirmed",
                        format!("unknown navigation was not retained: {refused}"),
                    )?;
                    no_input(&directory)?;
                    require(
                        counter(&directory, "stub-trust-navigation.jsonl")? == 1
                            && counter(&directory, "stub-trust-keys.jsonl")? == 0,
                        "uncertain startup navigation replayed before rendering",
                    )?;
                    fs::write(directory.join("trust-header-release"), b"release")?;
                    wait(|| {
                        let state: Value =
                            serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
                        Ok((state["trust_navigation_ready"] == true).then_some(()))
                    })?;
                    require(
                        cli(executable, &args)?["cleared"] == true,
                        "original navigation receipt did not permit trust closure",
                    )?;
                    let db = rusqlite::Connection::open_with_flags(
                        root.join("home/.airship/state/control.sqlite3"),
                        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                    )
                    .map_err(io::Error::other)?;
                    let count:i64 = db.query_row("SELECT count(*) FROM delivery_controls WHERE unit=?1 AND confirmed=1 AND json_extract(payload,'$.key') IN ('Up','Down')",[unit],|row|row.get(0)).map_err(io::Error::other)?;
                    require(
                        count == 1 && counter(&directory, "stub-trust-navigation.jsonl")? == 1,
                        "startup navigation lost its original receipt or repeated its key",
                    )?;
                } else if mode == "recover" {
                    drop(daemon.take());
                    let _ = child.wait(Duration::from_secs(10))?;
                    restart_fixture_service(root, executable, daemon)?;
                    let refused = envelope(executable, &args)?;
                    require(
                        refused["ok"] == false && refused["error"]["code"] == "dialog_unconfirmed",
                        format!("unknown key was not retained: {refused}"),
                    )?;
                    no_input(&directory)?;
                    require(
                        counter(&directory, "stub-trust-keys.jsonl")? == 1,
                        "uncertain trust Enter replayed",
                    )?;
                    fs::write(directory.join("trust-header-release"), b"release")?;
                    wait(|| {
                        Ok(
                            (cli(executable, &["show", unit])?["unit"]["blocked"].is_null())
                                .then_some(()),
                        )
                    })?;
                    let chosen = cli(executable, &args)?;
                    require(
                        chosen["cleared"] == true,
                        "saved trust closure could not be reconciled",
                    )?;
                } else {
                    fs::write(directory.join("trust-header-release"), b"release")?;
                    let status = child.wait(Duration::from_secs(10))?;
                    let chosen: Value = serde_json::from_slice(&fs::read(output)?)?;
                    require(
                        status.success()
                            && chosen["ok"] == true
                            && chosen["data"]["cleared"] == true,
                        format!("authentic binding stranded trust receipt: {chosen}"),
                    )?;
                }
            } else if mode == "reject" {
                let refused = envelope(executable, &args)?;
                require(
                    refused["ok"] == false
                        && matches!(
                            refused["error"]["code"].as_str(),
                            Some("not_running" | "dialog_unconfirmed")
                        ),
                    format!("native refusal reported successful trust choice: {refused}"),
                )?;
                for _ in 0..3 {
                    cli(executable, &["tick", "--fast"])?;
                }
                no_input(&directory)?;
                let queue = cli(executable, &["queue", "ls", unit])?;
                require(
                    queue["messages"][0]["id"] == accepted["message_id"]
                        && queue["messages"][0]["operation"] == accepted["operation_id"]
                        && queue["messages"][0]["status"] == "pending"
                        && counter(&directory, "stub-trust-keys.jsonl")? == 1,
                    "rejected trust changed or delivered queued work",
                )?;
                cli(executable, &["close", unit])?;
                fs::write(shim, saved)?;
                println!(
                    "idle trust {runtime} rejected: 1native refusal key, 0input/paste/Enter/receipts, original pending row/operation retained"
                );
                continue;
            } else {
                let chosen = cli(executable, &args)?;
                require(
                    chosen["cleared"] == true,
                    "deferred trust choice not confirmed",
                )?;
            }
            if mode == "navigate-same" {
                let db = rusqlite::Connection::open_with_flags(
                    root.join("home/.airship/state/control.sqlite3"),
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                )
                .map_err(io::Error::other)?;
                let count:i64=db.query_row("SELECT count(*) FROM delivery_controls WHERE unit=?1 AND confirmed=1 AND json_extract(payload,'$.key') IN ('Up','Down')",[unit],|row|row.get(0)).map_err(io::Error::other)?;
                require(
                    count == 1 && counter(&directory, "stub-trust-navigation.jsonl")? == 1,
                    "one dialog call repeated or lost its navigation key",
                )?;
            }
            let first = delivered(executable, unit, &accepted, &text)?;
            let session = first["session_id"]
                .as_str()
                .ok_or_else(|| io::Error::other("authentic session"))?;
            let state: Value =
                serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
            require(
                state["session_id"] == session && received(&directory)?.len() == 1,
                "first idle trust input duplicated or bound inauthentic ID",
            )?;
            launch(false)?;
            cli(executable, &["stop", unit])?;
            restart_fixture_service(root, executable, daemon)?;
            cli(executable, &["restart", unit])?;
            cli(
                executable,
                &["wait", unit, "--until", "ready", "--timeout", "25"],
            )?;
            let argv: Vec<String> =
                serde_json::from_slice(&fs::read(directory.join("stub-argv.json"))?)?;
            require(
                cli(executable, &["show", unit])?["unit"]["session_id"] == session
                    && argv.windows(2).any(|pair| {
                        matches!(pair[0].as_str(), "resume" | "--resume") && pair[1] == session
                    }),
                "trust continuation did not resume exact native conversation",
            )?;
            let continued = format!("@reply continued {runtime} {mode} reply");
            let next = cli(executable, &["send", unit, "--text", &continued, "--queue"])?;
            let second = delivered(executable, unit, &next, &continued)?;
            let rows = received(&directory)?;
            require(
                second["session_id"] == session
                    && rows.len() == 2
                    && rows[0]["text"] == text
                    && rows[1]["text"] == continued
                    && counter(&directory, "stub-paste.jsonl")? == 2
                    && counter(&directory, "stub-enter.jsonl")? == 2
                    && counter(&directory, "stub-trust-keys.jsonl")?
                        == usize::from(mode != "login"),
                "idle trust retry or resume duplicated native input/control",
            )?;
            cli(executable, &["close", unit])?;
            fs::write(shim, saved)?;
            println!(
                "idle startup {runtime} {mode}: {}native trust Enter, 2exact native inputs/receipts/ordered public replies, original accepted IDs, exact resume/service restart, 0duplicates",
                usize::from(mode != "login")
            );
        }
    }
    Ok(())
}
