use super::{
    composer::*,
    refresh::{conversation_with_environment, conversation_with_prompt},
    *,
};

const RUNTIMES: [&str; 2] = ["claude", "codex"];

fn working(label: &str, runtime: &str) -> TestResult<Fixture> {
    let label = format!("{label}-{runtime}");
    let (fixture, _) = conversation_with_prompt(&label, runtime, "", "Review notes")?;
    send(&fixture, "@work turn")?;
    until(&fixture, |row| {
        reached(row, "@work turn", "delivered") && row["activity"] == "working"
    })?;
    Ok(fixture)
}

pub(super) fn signal(fixture: &Fixture, event: &str) -> TestResult {
    let path = fixture.root.join("home/units/probe");
    Ok(std::fs::write(path.join(format!("turn-{event}")), "")?)
}

pub(super) fn waits(fixture: &Fixture, code: &str) -> TestResult<Value> {
    let row = until(fixture, |row| row["queue"]["waiting"]["code"] == code)?;
    let shown = &row["queue"]["waiting"];
    let status = fixture.run(&["status"]).ok_or("status")?;
    let status = &status["data"]["hosts"][0]["units"][0];
    assert_eq!(&status["queue"]["waiting"], shown);
    let listed = fixture.run(&["queue", "ls", "probe"]).ok_or("queue")?;
    assert_eq!(&listed["data"]["waiting"], shown);
    Ok(row)
}

pub(super) fn held(fixture: &Fixture, text: &str) -> TestResult {
    until(fixture, |row| {
        reached(row, text, "delivering") && stub(fixture)["held"] == serde_json::json!([text])
    })?;
    Ok(())
}

fn stub(fixture: &Fixture) -> Value {
    std::fs::read(fixture.root.join("home/units/probe/stub-state.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

#[test]
fn messages_reach_a_running_turn_once_in_order_across_a_restart_and_its_end() -> TestResult {
    for runtime in RUNTIMES {
        let mut fixture = working("turn", runtime)?;
        for text in ["First", "Second", "Third"] {
            send(&fixture, text)?;
        }
        held(&fixture, "First")?;
        waits(&fixture, "delivering")?;
        fixture.children[0].kill()?;
        fixture.children[0].wait()?;
        fixture.serve()?;
        std::thread::sleep(Duration::from_secs(2));
        held(&fixture, "First")?;
        assert!(reached(&unit(&fixture), "Second", "pending"));
        signal(&fixture, "step")?;
        until(&fixture, |row| reached(row, "First", "delivered"))?;
        held(&fixture, "Second")?;
        signal(&fixture, "step")?;
        held(&fixture, "Third")?;
        assert_eq!(unit(&fixture)["activity"], "working");
        signal(&fixture, "end")?;
        until(&fixture, |row| {
            reached(row, "Third", "delivered") && row["activity"] == "idle"
        })?;
        assert_eq!(received(&fixture)[2..], ["First", "Second", "Third"]);
        assert!(unit(&fixture)["queue"]["waiting"].is_null());
    }
    Ok(())
}

#[test]
fn a_long_message_recorded_as_a_paste_during_a_turn_is_confirmed_after_other_input() -> TestResult {
    let (fixture, _) = conversation_with_prompt("paste", "claude", "--collapse-paste", LATE_HOOKS)?;
    send(&fixture, "@work turn")?;
    until(&fixture, |row| {
        reached(row, "@work turn", "delivered") && row["activity"] == "working"
    })?;
    let lines: Vec<_> = (0..12)
        .map(|line| format!("Step {line}: water row {line}."))
        .collect();
    let text = lines.join("\n");
    send(&fixture, &text)?;
    held(&fixture, &text)?;
    fixture.tmux(&["send-keys", "-l", "mine"]).ok_or("type")?;
    until(&fixture, |_| stub(&fixture)["draft"] == "mine")?;
    fixture.tmux(&["send-keys", "Enter"]).ok_or("enter")?;
    until(&fixture, |_| {
        stub(&fixture)["held"] == serde_json::json!([text, "mine"])
    })?;
    let row = unit(&fixture);
    for _ in 0..2 {
        late_hook(&fixture, &row, "UserPromptSubmit")?;
    }
    assert!(!reached(&unit(&fixture), &text, "delivered"));
    signal(&fixture, "step")?;
    until(&fixture, |row| reached(row, &text, "delivered"))?;
    signal(&fixture, "end")?;
    until(&fixture, |row| row["activity"] == "idle")?;
    assert_eq!(received(&fixture)[2..], [text, "mine".into()]);
    Ok(())
}

#[test]
fn drafts_and_dialogs_hold_messages_during_a_turn() -> TestResult {
    for runtime in RUNTIMES {
        let fixture = working("guard", runtime)?;
        fixture.tmux(&["send-keys", "-l", "mine"]).ok_or("type")?;
        until(&fixture, |_| stub(&fixture)["draft"] == "mine")?;
        send(&fixture, "First")?;
        waits(&fixture, "draft_in_input")?;
        std::thread::sleep(Duration::from_secs(1));
        assert_eq!(stub(&fixture)["draft"], "mine");
        signal(&fixture, "dialog")?;
        until(&fixture, |_| stub(&fixture)["status"] == "waiting")?;
        waits(&fixture, "dialog_open")?;
        std::thread::sleep(Duration::from_secs(1));
        assert_eq!(stub(&fixture)["status"], "waiting");
        fixture.tmux(&["send-keys", "Enter"]).ok_or("answer")?;
        until(&fixture, |_| stub(&fixture)["status"] == "busy")?;
        fixture
            .tmux(&["send-keys", "-N", "4", "BSpace"])
            .ok_or("clear")?;
        held(&fixture, "First")?;
        signal(&fixture, "step")?;
        until(&fixture, |row| reached(row, "First", "delivered"))?;
        assert_eq!(received(&fixture)[2..], ["First"]);
    }
    Ok(())
}

#[test]
fn an_interrupt_never_sends_a_held_message_twice() -> TestResult {
    for runtime in RUNTIMES {
        let fixture = working("stop", runtime)?;
        send(&fixture, "First")?;
        held(&fixture, "First")?;
        fixture.tmux(&["send-keys", "Escape"]).ok_or("interrupt")?;
        if runtime == "codex" {
            until(&fixture, |row| reached(row, "First", "delivered"))?;
            assert_eq!(received(&fixture)[2..], ["First"]);
            continue;
        }
        until(&fixture, |row| reached(row, "First", "delivery_unknown"))?;
        for next in ["", "Second"] {
            if !next.is_empty() {
                send(&fixture, next)?;
            }
            until(&fixture, |row| row["blocked"]["kind"] == "input_held")?;
            waits(&fixture, "draft_in_input")?;
        }
        assert_eq!(received(&fixture).len(), 2);
        assert_eq!(stub(&fixture)["draft"], "First");
        fixture.tmux(&["send-keys", "Enter"]).ok_or("submit")?;
        until(&fixture, |row| {
            reached(row, "First", "delivered") && reached(row, "Second", "delivered")
        })?;
        assert_eq!(received(&fixture)[2..], ["First", "Second"]);
    }
    Ok(())
}

#[test]
#[ignore = "waits out the one minute stall limit"]
fn an_idle_session_that_takes_no_message_is_reported_until_it_does() -> TestResult {
    let (fixture, _) = conversation_with_prompt("stall", "claude", "", "Review notes")?;
    let partial = fixture.root.join("home/units/probe/prepaste-source");
    std::fs::write(&partial, "")?;
    until(&fixture, |_| stub(&fixture)["prepaste_source"] == true)?;
    send(&fixture, "First")?;
    std::thread::sleep(Duration::from_secs(62));
    let row = until(&fixture, |row| {
        row["queue"]["messages"][1]["error"]["code"] == "delivery_stalled"
    })?;
    assert_eq!(row["queue"]["waiting"]["fault"], true, "{row}");
    std::fs::remove_file(partial)?;
    let row = until(&fixture, |row| reached(row, "First", "delivered"))?;
    assert!(row["queue"]["messages"][1]["error"].is_null(), "{row}");
    Ok(())
}

#[test]
fn a_message_held_by_an_open_dialog_is_not_retried_every_tick() -> TestResult {
    let mut counted = Ok(());
    let (fixture, _) =
        conversation_with_environment("dialog-floor", "claude", "", "Review notes", |root| {
            counted = lane::counted_tmux(root);
            Vec::new()
        })?;
    counted?;
    send(&fixture, "@dialog question")?;
    until(&fixture, |row| row["blocked"]["source"] == "screen")?;
    let commands = || -> TestResult<usize> {
        Ok(std::fs::read_to_string(fixture.root.join("commands"))?
            .lines()
            .count())
    };
    let spent = || -> TestResult<usize> {
        std::thread::sleep(Duration::from_millis(500));
        let before = commands()?;
        std::thread::sleep(Duration::from_secs(3));
        Ok(commands()? - before)
    };
    let quiet = spent()?;
    send(&fixture, "After the dialog")?;
    let waiting = spent()?;
    assert!(reached(&unit(&fixture), "After the dialog", "pending"));
    println!("{quiet} tmux commands without a held message, {waiting} with one");
    assert!(waiting <= quiet + 6, "{quiet} grew to {waiting}");
    Ok(())
}
