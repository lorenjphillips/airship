use super::paste_recovery::received;
use super::*;

fn count(directory: &Path, name: &str) -> io::Result<usize> {
    match fs::read_to_string(directory.join(name)) {
        Ok(text) => Ok(text.lines().count()),
        Err(failure) if failure.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(failure) => Err(failure),
    }
}

fn settled(executable: &Path, unit: &str, before: bool) -> io::Result<Value> {
    let until = Instant::now() + Duration::from_secs(45);
    loop {
        let queue = cli(executable, &["queue", "ls", unit])?;
        let row = &queue["messages"][0];
        if row["status"] == "delivery_unknown" && row["error"]["details"]["receipt_closed"] == true
            || before && row["error"]["details"]["input_outcome"] == "not_attempted"
        {
            return Ok(row.clone());
        }
        require(
            Instant::now() < until,
            format!("observer deadline did not settle: {queue}"),
        )?;
        thread::sleep(Duration::from_millis(100));
    }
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
    for runtime in ["claude", "codex"] {
        if selection != "observer-failure" && !selection.ends_with(runtime) {
            continue;
        }
        for (phase, mode, publish) in [
            ("after", "once", false),
            ("after", "once", true),
            ("before", "once", true),
            ("after", "sustained", false),
            ("before", "sustained", false),
        ] {
            if selection != "observer-failure" && mode != "once" {
                continue;
            }
            for marker in [
                "observation-armed",
                "observation-sampled",
                "observation-checked",
                "observation-release",
            ] {
                let path = root.join(marker);
                if path.exists() {
                    fs::remove_file(path)?;
                }
            }
            let name = format!("observer-{runtime}-{phase}-{mode}-{publish}");
            let directory = root.join(&name);
            let workspace = root.join(format!("{name}-workspace"));
            fs::create_dir_all(&workspace)?;
            let shim = root.join("bin").join(runtime);
            let saved = fs::read(&shim)?;
            fs::write(
                &shim,
                format!(
                    "#!/bin/sh\nAIRSHIP_STUB_UNIT_DIR={} exec {} _stub-tui --emulate {runtime} --session-on-input --hooks-disabled \"$@\"\n",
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
                    "--runtime",
                    runtime,
                    "--cwd",
                    workspace
                        .to_str()
                        .ok_or_else(|| io::Error::other("workspace"))?,
                    "--idle",
                ],
            )?;
            cli(
                executable,
                &["wait", &name, "--until", "ready", "--timeout", "20"],
            )?;
            let shown = cli(executable, &["show", &name])?;
            let unit = shown["unit"]["unit_id"]
                .as_str()
                .ok_or_else(|| io::Error::other("unit"))?;
            let initial = cli(executable, &["transcript", unit])?;
            require(
                initial["events"].as_array().is_some_and(Vec::is_empty)
                    && received(&directory)?.is_empty(),
                "first input fixture already has native history",
            )?;
            fs::write(
                root.join("observation-fault.json"),
                json!({"unit":unit,"phase":phase,"mode":mode,"publish":publish}).to_string(),
            )?;
            let text = format!("@reply observer {runtime} {phase} {mode} reply");
            let started = Instant::now();
            let accepted = cli(executable, &["send", unit, "--text", &text, "--queue"])?;
            wait(|| Ok(root.join("observation-sampled").exists().then_some(())))?;
            wait(|| Ok(root.join("observation-checked").exists().then_some(())))?;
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
            require(
                (data["input_unavailable"] == true) == publish,
                format!("transient sampling changed the published availability: {data}"),
            )?;
            require(
                count(&directory, "stub-enter.jsonl")? == 0
                    && count(&directory, "stub-paste.jsonl")? == usize::from(phase == "after"),
                "pending observation allowed native input",
            )?;
            fs::write(root.join("observation-release"), b"release")?;
            if mode == "sustained" {
                let row = settled(executable, unit, phase == "before")?;
                require(
                    started.elapsed() >= Duration::from_secs(29),
                    format!("observer failure stopped before the render deadline: {row}"),
                )?;
                require(
                    row["id"] == accepted["message_id"]
                        && row["operation"] == accepted["operation_id"]
                        && row["native_event_id"].is_null()
                        && received(&directory)?.is_empty()
                        && count(&directory, "stub-enter.jsonl")? == 0
                        && count(&directory, "stub-paste.jsonl")? == usize::from(phase == "after"),
                    "observer timeout submitted input, changed acceptance or fabricated a receipt",
                )?;
                require(
                    if phase == "before" {
                        row["status"] == "pending"
                    } else {
                        row["status"] == "delivery_unknown"
                    },
                    "observer deadline lost its paste boundary",
                )?;
                println!(
                    "observer {runtime} {phase} deadline: {} ms, native input not submitted",
                    started.elapsed().as_millis()
                );
                restart_fixture_service(root, executable, daemon)?;
            }
            fs::remove_file(root.join("observation-fault.json"))?;
            if phase == "after" && mode == "sustained" {
                for _ in 0..3 {
                    cli(executable, &["tick", "--fast"])?;
                }
                let queue = cli(executable, &["queue", "ls", unit])?;
                require(
                    queue["messages"][0]["status"] == "delivery_unknown"
                        && queue["messages"][0]["native_event_id"].is_null()
                        && received(&directory)?.is_empty()
                        && count(&directory, "stub-enter.jsonl")? == 0
                        && count(&directory, "stub-paste.jsonl")? == 1,
                    "unknown observer timeout replayed after recovery",
                )?;
                println!(
                    "observer {runtime} after sustained: deadline >=29s, 1paste, 0Enter/input/receipt/reply, unknown retained across restart, 0replays"
                );
            } else {
                let row = idle_trust::delivered(executable, unit, &accepted, &text)?;
                let state: Value =
                    serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
                require(
                    state["session_id"] == row["session_id"]
                        && received(&directory)?.len() == 1
                        && count(&directory, "stub-paste.jsonl")? == 1
                        && count(&directory, "stub-enter.jsonl")? == 1,
                    "observer recovery changed native identity or duplicated input",
                )?;
                restart_fixture_service(root, executable, daemon)?;
                let retained = idle_trust::delivered(executable, unit, &accepted, &text)?;
                require(
                    retained["native_event_id"] == row["native_event_id"]
                        && retained["session_id"] == state["session_id"]
                        && received(&directory)?.len() == 1
                        && count(&directory, "stub-paste.jsonl")? == 1
                        && count(&directory, "stub-enter.jsonl")? == 1,
                    "settled observer recovery replayed",
                )?;
                println!(
                    "observer {runtime} {phase} {mode} published={publish}: 1paste, 1Enter, 1input, 1receipt, 1public reply, authentic ID persisted across restart, 0replays"
                );
            }
            let failure: Value =
                serde_json::from_slice(&fs::read(root.join("observation-sampled"))?)?;
            let expected = usize::from(phase != "after" || mode != "sustained");
            let receipts: i64 = db
                .query_row(
                    "SELECT count(*) FROM delivery_native_receipts WHERE unit=?1",
                    [unit],
                    |row| row.get(0),
                )
                .map_err(io::Error::other)?;
            let page = complete_transcript(executable, unit)?;
            let events = page["events"]
                .as_array()
                .ok_or_else(|| io::Error::other("public transcript events"))?;
            require(
                receipts == i64::from(expected == 1)
                    && events
                        .iter()
                        .filter(|event| event["kind"] == "user" && event["text"] == text)
                        .count()
                        == expected
                    && events
                        .iter()
                        .filter(|event| event["kind"] == "assistant")
                        .count()
                        == expected,
                "observer recovery has an incorrect receipt or public transcript count",
            )?;
            require(
                failure["code"] == "runtime_observation_unavailable",
                format!("inspection failure reported wrong error code: {failure}"),
            )?;
            cli(executable, &["close", unit])?;
            fs::write(shim, saved)?;
        }
    }
    Ok(())
}
