use super::*;

fn until<T>(mut check: impl FnMut() -> io::Result<Option<T>>) -> io::Result<T> {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if let Some(value) = check()? {
            return Ok(value);
        }
        require(
            Instant::now() < deadline,
            "activity did not converge within its bounded deadline",
        )?;
        thread::sleep(Duration::from_millis(100));
    }
}

fn confirmed(executable: &Path, name: &str, id: &Value, text: &str, reply: &str) -> io::Result<()> {
    until(|| {
        let queue = cli(executable, &["queue", "ls", name])?;
        let transcript = complete_transcript(executable, name)?;
        let events = transcript["events"]
            .as_array()
            .ok_or_else(|| io::Error::other("transcript events missing"))?;
        Ok((queue["messages"].as_array().is_some_and(|rows| {
            rows.iter().any(|row| {
                row["id"] == *id
                    && row["status"] == "delivered"
                    && row["native_event_id"].is_string()
                    && events.iter().any(|event| {
                        event["id"] == row["native_event_id"]
                            && event["kind"] == "user"
                            && event["text"] == text
                    })
            })
        }) && events
            .iter()
            .filter(|event| event["kind"] == "user" && event["text"] == text)
            .count()
            == 1
            && events
                .iter()
                .filter(|event| event["kind"] == "assistant" && event["text"] == reply)
                .count()
                == 1)
            .then_some(()))
    })
}

pub(super) fn run(
    root: &Path,
    executable: &Path,
    runtime: &str,
    name: &str,
    shim: &Path,
    restart_only: bool,
    daemon: &mut Option<OwnedChild>,
) -> io::Result<()> {
    let directory = root.join("first-message");
    let original = fs::read_to_string(shim)?;
    fs::write(shim, original.replacen("AIRSHIP_STUB_UNIT_DIR=", &format!("if [ \"$PWD\" != {} ]; then set -- --workspace-trust \"$@\"; fi\nAIRSHIP_STUB_UNIT_DIR=", quote(&root.join("first-workspace"))), 1))?;
    let flows: &[&str] = if restart_only {
        &["restart"]
    } else {
        &["move", "cancel", "restart"]
    };
    for &mode in flows {
        cli(
            executable,
            &["wait", name, "--until", "ready", "--timeout", "30"],
        )?;
        let before = cli(executable, &["show", name])?;
        let count = paste_recovery::received(&directory)?.len();
        let text = format!("@lose-end\n@await-end release-{mode}\n@reply lost end {mode}");
        let sent = cli(executable, &["send", name, "--text", &text, "--queue"])?;
        wait(|| {
            let state: Value =
                serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
            let shown = cli(executable, &["show", name])?;
            Ok((state["await_end"] == format!("release-{mode}")
                && shown["unit"]["activity"] == "working")
                .then_some(()))
        })?;
        let id = if mode != "restart" {
            let accepted = cli(
                executable,
                &[
                    "move",
                    name,
                    "--to",
                    "local",
                    "--when",
                    "idle",
                    "--detach",
                    "--note",
                    "@reply recovered move continuation",
                ],
            )?;
            let id = accepted["move_id"]
                .as_str()
                .ok_or_else(|| io::Error::other("move id missing"))?
                .to_owned();
            until(|| {
                let shown = cli(executable, &["move", "show", &id])?;
                Ok((shown["src_record"]["phase"] == "quiesce").then_some(()))
            })?;
            let busy_until =
                Instant::now() + Duration::from_secs(if mode == "move" { 22 } else { 1 });
            loop {
                cli(executable, &["tick", "--fast"])?;
                let shown = cli(executable, &["show", name])?;
                let moved = cli(executable, &["move", "show", &id])?;
                require(
                    shown["unit"]["activity"] == "working"
                        && shown["unit"]["launch_id"] == before["unit"]["launch_id"]
                        && moved["src_record"]["phase"] == "quiesce"
                        && moved["src_record"]["state"] == "quiescing",
                    "running turn escaped quiesce",
                )?;
                if Instant::now() >= busy_until {
                    break;
                }
                thread::sleep(Duration::from_millis(500));
            }
            Some(id)
        } else {
            drop(daemon.take());
            None
        };
        let released = Instant::now();
        fs::write(directory.join(format!("release-{mode}")), b"1")?;
        wait(|| {
            let state: Value =
                serde_json::from_slice(&fs::read(directory.join("stub-state.json"))?)?;
            Ok(
                (state["status"] == "idle" && state["last_message"] == format!("lost end {mode}"))
                    .then_some(()),
            )
        })?;
        if mode == "cancel" {
            cli(
                executable,
                &[
                    "move",
                    "cancel",
                    id.as_deref().ok_or_else(|| io::Error::other("cancel id"))?,
                ],
            )?;
        }
        if mode == "restart" {
            restart_fixture_service(root, executable, daemon)?;
        }
        if mode == "move" {
            let id = id.as_deref().ok_or_else(|| io::Error::other("move id"))?;
            until(|| {
                let moved = cli(executable, &["move", "show", id])?;
                require(
                    moved["src_record"]["error"].is_null(),
                    format!("Move failed after lost end: {moved}"),
                )?;
                Ok((moved["src_record"]["state"] == "released"
                    && moved["dst_record"]["state"] == "committed")
                    .then_some(()))
            })?;
            let moved = cli(executable, &["move", "show", id])?;
            require(
                moved["dst_record"]["report"]["continuation"]["status"] == "delivered"
                    && moved["dst_record"]["report"]["continuation"]["receipt"].is_string(),
                "Move continuation receipt missing",
            )?;
            let transcript = complete_transcript(executable, name)?;
            require(
                transcript["events"].as_array().is_some_and(|events| {
                    events
                        .iter()
                        .filter(|event| {
                            event["kind"] == "assistant"
                                && event["text"] == "recovered move continuation"
                        })
                        .count()
                        == 1
                }),
                "Move continuation reply missing",
            )?;
            for _ in 0..2 {
                cli(executable, &["move", "resume", id])?;
            }
        } else {
            let continued = format!("@reply usable after {mode}");
            let queued = cli(executable, &["send", name, "--text", &continued, "--queue"])?;
            confirmed(
                executable,
                name,
                &queued["message_id"],
                &continued,
                &format!("usable after {mode}"),
            )?;
        }
        confirmed(
            executable,
            name,
            &sent["message_id"],
            &text,
            &format!("lost end {mode}"),
        )?;
        cli(
            executable,
            &["wait", name, "--until", "ready", "--timeout", "30"],
        )?;
        let after = cli(executable, &["show", name])?;
        require(
            after["unit"]["session_id"] == before["unit"]["session_id"]
                && after["unit"]["activity"] == "idle",
            "activity recovery changed conversation or remained working",
        )?;
        if mode != "move" {
            require(
                after["unit"]["launch_id"] == before["unit"]["launch_id"]
                    && after["unit"]["pane"] == before["unit"]["pane"],
                "cancel or service recovery replaced the native launch",
            )?;
        }
        let received = paste_recovery::received(&directory)?;
        require(
            received.len() == count + 2
                && received.iter().filter(|row| row["text"] == text).count() == 1,
            "lost-end input or continuation replayed",
        )?;
        println!(
            "activity {runtime}/{mode}: lost turn-end, same session, 2 inputs, 2 receipts, 2 public replies, 0 replay; release to usable {} ms; {}",
            released.elapsed().as_millis(),
            if mode == "restart" {
                "no Move; same launch and pane"
            } else {
                "live busy turn stayed in quiesce"
            }
        );
    }
    cli(executable, &["close", name])?;
    Ok(())
}
