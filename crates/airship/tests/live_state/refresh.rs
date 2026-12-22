use super::*;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn conversation(runtime: &str, flags: &str) -> TestResult<(Fixture, Value)> {
    conversation_with_prompt(&format!("ref-{runtime}"), runtime, flags, "Review notes")
}

pub(super) fn conversation_with_prompt(
    label: &str,
    runtime: &str,
    flags: &str,
    prompt: &str,
) -> TestResult<(Fixture, Value)> {
    let fixture = Fixture::start_with(label, "250", |root| {
        let root = root.canonicalize()?;
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin)?;
        std::fs::create_dir_all(root.join("user"))?;
        let shim = bin.join(runtime);
        std::fs::write(
            &shim,
            format!(
                "#!/bin/sh\nexec '{}' _stub-tui --emulate {runtime} {flags} \"$@\"\n",
                env!("CARGO_BIN_EXE_airship")
            ),
        )?;
        std::fs::set_permissions(shim, std::fs::Permissions::from_mode(0o755))?;
        Ok(vec![
            (
                "PATH".into(),
                format!(
                    "{}:{}",
                    bin.display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            ),
            ("HOME".into(), root.join("user").display().to_string()),
        ])
    })?;
    let work = fixture.root.join("work");
    let started = fixture
        .run(&[
            "start",
            "probe",
            "--host",
            "local",
            "--runtime",
            runtime,
            "--cwd",
            work.to_str().ok_or("path")?,
            "--idle",
            "--cap",
            "+refresh,+restart",
        ])
        .ok_or("start")?;
    assert_eq!(started["ok"], true, "{started}");
    let notes = work.join("notes.txt");
    std::fs::write(&notes, "Synthetic notes")?;
    let mut args = vec!["send", "probe", "--text", prompt, "--queue"];
    if runtime == "codex" {
        args[3] = "Review\tnotes";
        args.extend(["--attach", notes.to_str().ok_or("notes")?]);
    }
    let sent = fixture.run(&args).ok_or("send")?;
    assert_eq!(sent["ok"], true, "{sent}");
    let start = Instant::now();
    loop {
        let row = unit(&fixture);
        if row["activity"] == "idle"
            && row["queue"]["messages"][0]["status"] == "delivered"
            && row["session_id"].is_string()
        {
            return Ok((fixture, row));
        }
        if start.elapsed() > Duration::from_secs(15) {
            return Err(format!("input not confirmed: {row}").into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn transcript(fixture: &Fixture, session: Option<&str>) -> TestResult<Value> {
    let mut args = vec!["transcript", "probe", "--tail", "20"];
    if let Some(id) = session {
        args.extend(["--session", id]);
    }
    let reply = fixture.run(&args).ok_or("transcript")?;
    assert_eq!(reply["ok"], true, "{reply}");
    Ok(reply["data"].clone())
}

#[test]
fn immediate_compact_preserves_session_and_chat() -> TestResult {
    let (fixture, row) = conversation("codex", "--collapse-paste --session-on-input")?;
    assert_eq!(row["caps"]["refresh"], true);
    let before = transcript(&fixture, None)?;
    let retained = transcript(&fixture, row["session_id"].as_str())?;
    for page in [&before, &retained] {
        assert!(page["events"].to_string().contains("Review"));
    }
    let cursor = before["cursor"].as_str().ok_or("follow cursor")?;
    let reply = fixture.run(&["refresh", "probe"]).ok_or("refresh")?;
    assert_eq!(reply["ok"], true, "{reply}");
    assert_eq!(reply["data"]["mode"], "compact");
    let page = transcript(&fixture, None)?;
    assert!(page["events"].to_string().contains("/compact"), "{page}");
    let delta = fixture
        .run(&["transcript", "probe", "--after", cursor])
        .ok_or("follow")?;
    assert_eq!(delta["ok"], true, "{delta}");
    assert_ne!(delta["data"]["reset"], true);
    assert!(
        delta["data"]["events"].to_string().contains("/compact"),
        "{delta}"
    );
    assert_eq!(unit(&fixture)["session_id"], row["session_id"]);
    Ok(())
}

#[test]
fn unavailable_handoff_preserves_conversation() -> TestResult {
    let (fixture, row) = conversation("claude", "")?;
    let before = transcript(&fixture, None)?;
    assert_eq!(row["caps"]["refresh"], false, "{row}");
    assert_eq!(row["caps"]["restart"], true);
    assert_eq!(row["caps"]["auto"], true);
    assert!(
        row["caps_reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("cannot verify"))
    );
    assert!(before["events"].to_string().contains("Review"));
    let status = fixture.run(&["status"]).ok_or("status")?;
    assert_eq!(
        status["data"]["hosts"][0]["units"][0]["caps"]["refresh"], false,
        "{status}"
    );
    for args in [&["refresh", "probe"][..], &["refresh", "probe", "--queue"]] {
        let reply = fixture.run(args).ok_or("refresh")?;
        assert_eq!(reply["error"]["code"], "no_refresh_cap", "{reply}");
        assert_eq!(reply["error"]["message"], row["caps_reason"]);
    }
    assert_eq!(unit(&fixture)["session_id"], row["session_id"]);
    assert_eq!(transcript(&fixture, None)?["events"], before["events"]);
    Ok(())
}

#[test]
fn confirmed_claude_reminder_examples_survive_chat_reads() -> TestResult {
    for prompt in [
        "before <system-reminder>sample</system-reminder> after",
        "<system-reminder>sample</system-reminder>",
    ] {
        let (fixture, row) = conversation_with_prompt("reminder", "claude", "", prompt)?;
        let session = row["session_id"].as_str().ok_or("session")?;
        let id = row["queue"]["messages"][0]["native_event_id"]
            .as_str()
            .ok_or("receipt")?;
        for selected in [None, Some(session)] {
            let page = transcript(&fixture, selected)?;
            let event = page["events"]
                .as_array()
                .ok_or("events")?
                .iter()
                .find(|event| event["id"] == id)
                .ok_or("missing submitted message")?;
            assert_eq!(event["kind"], "user");
            assert_eq!(event["text"], prompt);
        }
    }
    Ok(())
}

#[test]
fn transcript_reads_succeed_while_the_runtime_is_still_appending() -> TestResult {
    let (fixture, row) = conversation_with_prompt("growing", "claude", "", "Review notes")?;
    let session = row["session_id"].as_str().ok_or("session")?;
    let name = format!("{session}.jsonl");
    let mut pending = vec![fixture.root.join("user/.claude/projects")];
    let mut path = None;
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(directory)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                pending.push(entry.path());
            } else if entry.file_name().to_str() == Some(&name) {
                path = Some(entry.path());
            }
        }
    }
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(path.ok_or("transcript file")?)?;
    let (stop, stopped) = mpsc::channel::<()>();
    let record = serde_json::json!({"type":"mode","sessionId":session,"mode":"synthetic"});
    let writer = std::thread::spawn(move || -> std::io::Result<()> {
        while stopped.try_recv() == Err(mpsc::TryRecvError::Empty) {
            serde_json::to_writer(&mut file, &record)?;
            std::io::Write::write_all(&mut file, b"\n")?;
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        Ok(())
    });
    let live = ["transcript", "probe", "--tail", "20"];
    let retained = ["transcript", "probe", "--tail", "20", "--session", session];
    let replies: Vec<_> = (0..6)
        .map(|read| fixture.run(if read % 2 == 0 { &live } else { &retained }))
        .collect();
    drop(stop);
    writer.join().map_err(|_| "writer")??;
    for reply in replies {
        let reply = reply.ok_or("transcript")?;
        assert_eq!(reply["ok"], true, "{reply}");
        assert!(reply["data"]["events"].to_string().contains("Review"));
    }
    Ok(())
}
