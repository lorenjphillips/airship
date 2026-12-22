use super::{
    composer::{reached, received, send, until},
    refresh::conversation_with_prompt,
    *,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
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

fn signal(fixture: &Fixture, event: &str) -> TestResult {
    let path = fixture.root.join("home/units/probe");
    Ok(std::fs::write(path.join(format!("turn-{event}")), "")?)
}

fn waits(fixture: &Fixture, code: &str) -> TestResult {
    let row = until(fixture, |row| row["queue"]["waiting"]["code"] == code)?;
    let shown = &row["queue"]["waiting"];
    let status = fixture.run(&["status"]).ok_or("status")?;
    let listed = fixture.run(&["queue", "ls", "probe"]).ok_or("queue")?;
    let rows = [
        &status["data"]["hosts"][0]["units"][0]["queue"],
        &listed["data"],
    ];
    for queue in rows {
        assert_eq!(&queue["waiting"], shown, "{listed}");
    }
    Ok(())
}

fn held(fixture: &Fixture, text: &str) -> TestResult {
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
        let keys = fixture.root.join("home/units/probe/stub-dialog-keys.jsonl");
        assert!(!keys.exists());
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
        send(&fixture, "Second")?;
        until(&fixture, |row| row["blocked"]["kind"] == "input_held")?;
        waits(&fixture, "draft_in_input")?;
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
