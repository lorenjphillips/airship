use super::*;
use super::{idle_trust::delivered, paste_recovery::received};

fn observation(root: &Path, name: &str) -> io::Result<Value> {
    let db = rusqlite::Connection::open_with_flags(
        root.join("home/.airship/state/control.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(io::Error::other)?;
    let data: String = db
        .query_row(
            "SELECT o.data FROM runtime_observations o JOIN units u ON u.id=o.unit WHERE u.name=?1",
            [name],
            |row| row.get(0),
        )
        .map_err(io::Error::other)?;
    serde_json::from_str(&data).map_err(io::Error::other)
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
    let selection = std::env::var("AIRSHIP_DELIVERY_CASE").unwrap_or_default();
    for mode in ["disappear", "neighbor", "complete", "bound-loss"] {
        if selection != "startup-source" && selection != format!("startup-source-{mode}") {
            continue;
        }
        let name = format!("startup-source-{mode}");
        let directory = root.join(&name);
        let workspace = root.join(format!("{name}-workspace"));
        fs::create_dir_all(&workspace)?;
        let shim = root.join("bin/codex");
        let saved = fs::read(&shim)?;
        fs::write(
            &shim,
            format!(
                "#!/bin/sh\nAIRSHIP_STUB_UNIT_DIR={} exec {} _stub-tui --emulate codex --session-on-input --hooks-disabled --startup-source={mode} \"$@\"\n",
                quote(&directory),
                quote(&fake)
            ),
        )?;
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o700))?;
        cli(
            executable,
            &[
                "start",
                &name,
                "--idle",
                "--runtime",
                "codex",
                "--cwd",
                workspace
                    .to_str()
                    .ok_or_else(|| io::Error::other("workspace"))?,
            ],
        )?;
        wait(|| {
            Ok(fs::read(directory.join("stub-state.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .filter(|state| state["startup_source"] == mode))
        })?;
        let shown = wait(|| {
            cli(executable, &["tick", "--fast"])?;
            let shown = cli(executable, &["show", &name])?;
            Ok((if mode == "bound-loss" {
                shown["unit"]["session_id"].is_string()
                    && shown["unit"]["observation_complete"] == true
            } else {
                shown["unit"]["observation_complete"] == false
                    || shown["unit"]["session_id"].is_string()
            })
            .then_some(shown))
        })?;
        require(
            if mode == "bound-loss" {
                shown["unit"]["session_id"] == "bbbbbbbb-bbbb-4ccc-8ddd-eeeeeeeeeeee"
            } else {
                shown["unit"]["session_id"].is_null()
            },
            format!(
                "unselected partial source or read-only neighbor bound a native conversation: {shown}"
            ),
        )?;
        require(
            complete_transcript(executable, &name)?["events"]
                .as_array()
                .is_some_and(|events| {
                    if mode == "bound-loss" {
                        events.len() == 1
                            && events[0]["kind"] == "notice"
                            && events[0]["text"] == "Session started."
                    } else {
                        events.is_empty()
                    }
                }),
            "source discovery fabricated transcript events",
        )?;
        if mode != "bound-loss" {
            wait(|| {
                cli(executable, &["tick", "--fast"])?;
                let data = observation(root, &name)?;
                Ok((data["source_present"] == true
                    && data["complete"] == false
                    && data["observation"]["session_id"].is_null())
                .then_some(()))
            })?;
        }
        if mode == "bound-loss" {
            fs::write(directory.join("source-release"), b"release")?;
            wait(|| {
                let current = cli(executable, &["show", &name])?;
                Ok((current["unit"]["observation_complete"] == false
                    && current["unit"]["activity"] == "unknown"
                    && current["unit"]["session_id"] == shown["unit"]["session_id"])
                    .then_some(()))
            })?;
        }
        let text = format!("@reply first {mode} source reply");
        let accepted = cli(executable, &["send", &name, "--text", &text, "--queue"])?;
        for _ in 0..3 {
            cli(executable, &["tick", "--fast"])?;
            require(
                received(&directory)?.is_empty(),
                "partial source accepted input",
            )?;
        }
        fs::write(directory.join("source-release"), b"release")?;
        wait(|| {
            Ok(fs::read(directory.join("stub-state.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .filter(|state| state["source_released"] == true))
        })?;
        if mode == "bound-loss" {
            restart_fixture_service(root, executable, daemon)?;
            for _ in 0..3 {
                cli(executable, &["tick", "--fast"])?;
                let current = cli(executable, &["show", &name])?;
                require(
                    current["unit"]["session_id"] == shown["unit"]["session_id"]
                        && current["unit"]["observation_complete"] == false
                        && received(&directory)?.is_empty(),
                    "authenticated source loss reopened unused launch permission",
                )?;
            }
            fs::write(directory.join("source-restore"), b"restore")?;
        }
        let first = delivered(executable, &name, &accepted, &text)?;
        let session = first["session_id"]
            .as_str()
            .ok_or_else(|| io::Error::other("native session"))?;
        let state: Value = serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
        require(
            state["session_id"] == session
                && session != "11111111-2222-4333-8444-555555555555"
                && received(&directory)?.len() == 1,
            "first source receipt lacks authentic native identity or duplicated input",
        )?;
        cli(executable, &["stop", &name])?;
        restart_fixture_service(root, executable, daemon)?;
        cli(executable, &["restart", &name])?;
        cli(
            executable,
            &["wait", &name, "--until", "ready", "--timeout", "25"],
        )?;
        let argv: Vec<String> =
            serde_json::from_slice(&fs::read(directory.join("stub-argv.json"))?)?;
        require(
            argv.windows(2)
                .any(|pair| pair[0] == "resume" && pair[1] == session),
            "source recovery did not resume exact native ID",
        )?;
        let continued = format!("@reply continued {mode} source reply");
        let next = cli(
            executable,
            &["send", &name, "--text", &continued, "--queue"],
        )?;
        let second = delivered(executable, &name, &next, &continued)?;
        let rows = received(&directory)?;
        require(
            second["session_id"] == session
                && rows.len() == 2
                && rows[0]["text"] == text
                && rows[1]["text"] == continued
                && fs::read_to_string(directory.join("stub-paste.jsonl"))?
                    .lines()
                    .count()
                    == 2
                && fs::read_to_string(directory.join("stub-enter.jsonl"))?
                    .lines()
                    .count()
                    == 2,
            "source recovery repeated or redirected accepted input",
        )?;
        cli(executable, &["close", &name])?;
        fs::write(&shim, saved)?;
        println!(
            "startup source {mode}: 2exact native inputs/receipts/ordered public replies, authentic ID, exact resume/service restart, 0duplicates"
        );
    }
    if matches!(selection.as_str(), "startup-source" | "startup-source-loss") {
        loss_after_paste(root, executable, daemon)?;
    }
    Ok(())
}

fn loss_after_paste(
    root: &Path,
    executable: &Path,
    daemon: &mut Option<OwnedChild>,
) -> io::Result<()> {
    for runtime in ["claude", "codex"] {
        let name = format!("source-loss-after-paste-{runtime}");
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
                "#!/bin/sh\nAIRSHIP_STUB_UNIT_DIR={} exec {} _stub-tui --emulate {runtime} --hooks-disabled --source-loss-on-paste \"$@\"\n",
                quote(&directory),
                quote(&fake)
            ),
        )?;
        fs::set_permissions(&shim, fs::Permissions::from_mode(0o700))?;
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
        cli(
            executable,
            &["wait", &name, "--until", "ready", "--timeout", "25"],
        )?;
        let shown = cli(executable, &["show", &name])?;
        let session = shown["unit"]["session_id"].clone();
        require(
            session.is_string() && shown["unit"]["observation_complete"] == true,
            "source loss fixture lacks authenticated initial source",
        )?;
        let accepted = cli(
            executable,
            &[
                "send",
                &name,
                "--text",
                "retained uncertain source input",
                "--queue",
            ],
        )?;
        wait(|| {
            let data = observation(root, &name)?;
            Ok((data["source_present"] == false
                && data["input_error"]
                    .as_str()
                    .is_some_and(|reason| reason.contains("unavailable")))
            .then_some(()))
        })?;
        wait(|| {
            let queue = cli(executable, &["queue", "ls", &name])?;
            Ok((queue["messages"][0]["id"] == accepted["message_id"]
                && queue["messages"][0]["status"] == "delivery_unknown")
                .then_some(()))
        })?;
        require(
            received(&directory)?.is_empty()
                && !directory.join("stub-enter.jsonl").exists()
                && fs::read_to_string(directory.join("stub-paste.jsonl"))?
                    .lines()
                    .count()
                    == 1,
            "source loss crossed native Enter or repeated paste",
        )?;
        restart_fixture_service(root, executable, daemon)?;
        fs::write(directory.join("source-restore"), b"restore")?;
        wait(|| {
            Ok(fs::read(directory.join("stub-state.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .filter(|state| state["source_restored"] == true))
        })?;
        for _ in 0..4 {
            cli(executable, &["tick", "--fast"])?;
            let queue = cli(executable, &["queue", "ls", &name])?;
            require(
                queue["messages"][0]["id"] == accepted["message_id"]
                    && queue["messages"][0]["operation"] == accepted["operation_id"]
                    && queue["messages"][0]["status"] == "delivery_unknown"
                    && queue["messages"][0]["native_event_id"].is_null()
                    && cli(executable, &["show", &name])?["unit"]["session_id"] == session,
                "source restoration replayed or retargeted unknown accepted input",
            )?;
        }
        require(
            received(&directory)?.is_empty()
                && !directory.join("stub-enter.jsonl").exists()
                && fs::read_to_string(directory.join("stub-paste.jsonl"))?
                    .lines()
                    .count()
                    == 1,
            "restored source repeated uncertain input",
        )?;
        cli(executable, &["close", &name])?;
        fs::write(shim, saved)?;
        println!(
            "source loss after paste {runtime}: 1paste, 0Enter/receipt/replay, authentic ID and original unknown message/operation retained across service restart and exact-source restoration"
        );
    }
    Ok(())
}
