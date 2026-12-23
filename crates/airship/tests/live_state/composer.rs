use super::{mid_turn::waits, refresh::conversation_with_prompt, *};

pub(super) type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

pub(super) fn received(fixture: &Fixture) -> Vec<String> {
    std::fs::read_to_string(fixture.root.join("home/units/probe/stub-received.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|row| row["text"].as_str().map(str::to_owned))
        .collect()
}

pub(super) fn send(fixture: &Fixture, text: &str) -> TestResult {
    let args = ["send", "probe", "--text", text, "--queue"];
    fixture.run(&args).map(|_| ()).ok_or("send".into())
}

pub(super) fn until(fixture: &Fixture, met: impl Fn(&Value) -> bool) -> TestResult<Value> {
    let start = Instant::now();
    loop {
        let row = unit(fixture);
        if met(&row) {
            return Ok(row);
        }
        if start.elapsed() > Duration::from_secs(20) {
            let screen = fixture.tmux(&["capture-pane", "-p"]).ok_or("capture")?;
            return Err(format!("{row}\n{}", String::from_utf8(screen.stdout)?).into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub(super) fn reached(row: &Value, text: &str, status: &str) -> bool {
    let messages = row["queue"]["messages"].as_array();
    messages
        .into_iter()
        .flatten()
        .any(|message| message["text"] == text && message["status"] == status)
}

#[test]
fn long_wrapped_text_over_a_suggested_prompt_is_submitted_exactly_once() -> TestResult {
    for runtime in ["claude", "codex"] {
        let (fixture, _) = conversation_with_prompt(
            &format!("tall-{runtime}"),
            runtime,
            "--composer-rows 4",
            "Review notes",
        )?;
        let text = long_text();
        send(&fixture, &text)?;
        send(&fixture, "Second message")?;
        until(&fixture, |row| {
            reached(row, &text, "delivered") && reached(row, "Second message", "delivered")
        })?;
        assert_eq!(received(&fixture)[1..], [text, "Second message".into()]);
    }
    Ok(())
}

fn long_text() -> String {
    let words: Vec<_> = (0..90).map(|word| format!("word{word:03}")).collect();
    words.join(" ")
}

#[test]
fn leftover_paste_is_submitted_once_before_the_next_message() -> TestResult {
    for (runtime, first) in [("claude", long_text()), ("codex", "continue".into())] {
        let (fixture, _) = conversation_with_prompt(
            &format!("leftover-{runtime}"),
            runtime,
            "--composer-rows 4 --paste-torn-ms 1500",
            "Review notes",
        )?;
        send(&fixture, &first)?;
        until(&fixture, |row| reached(row, &first, "delivery_unknown"))?;
        if runtime == "claude" {
            until(&fixture, |row| reached(row, &first, "delivered"))?;
        }
        send(&fixture, "Second message")?;
        until(&fixture, |row| {
            reached(row, &first, "delivered") && reached(row, "Second message", "delivered")
        })?;
        assert_eq!(received(&fixture)[1..], [first, "Second message".into()]);
    }
    Ok(())
}

#[test]
fn typed_draft_is_untouched_and_the_hold_is_visible() -> TestResult {
    let (fixture, _) = conversation_with_prompt(
        "draft",
        "claude",
        "--composer-rows 4",
        &format!("@draft {}", long_text()),
    )?;
    let idle = waits(&fixture, "draft_in_input")?;
    assert!(idle["blocked"].is_null(), "{idle}");
    send(&fixture, "First message")?;
    send(&fixture, "Second message")?;
    let held = until(&fixture, |row| row["blocked"]["kind"] == "input_held")?;
    assert_eq!(held["activity"], "needs_you");
    let text = held["blocked"]["text"].as_str().ok_or("hold text")?;
    assert!(
        text.contains("text that Airship can't confirm. It may be an earlier message"),
        "{text}"
    );
    let status = fixture.run(&["status"]).ok_or("status")?;
    let listed = &status["data"]["hosts"][0]["units"][0];
    assert_eq!(listed["blocked"], held["blocked"]);
    assert_eq!(listed["activity"], "needs_you");
    waits(&fixture, "draft_in_input")?;
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(received(&fixture).len(), 1);
    let screen = fixture.tmux(&["capture-pane", "-p"]).ok_or("capture")?;
    let screen = String::from_utf8(screen.stdout)?;
    assert!(screen.contains("word089"), "{screen}");
    assert!(!screen.contains("First message"), "{screen}");
    fixture.tmux(&["send-keys", "-N", "800", "BSpace"]);
    until(&fixture, |row| {
        reached(row, "First message", "delivered") && reached(row, "Second message", "delivered")
    })?;
    assert_eq!(received(&fixture)[1..], ["First message", "Second message"]);
    assert!(unit(&fixture)["blocked"].is_null());
    Ok(())
}

fn listed(fixture: &Fixture) -> TestResult<Value> {
    let status = fixture.run(&["status"]).ok_or("status")?;
    Ok(status["data"]["hosts"][0]["units"][0].clone())
}

pub(super) fn late_hook(fixture: &Fixture, row: &Value, event: &str) -> TestResult {
    let payload = serde_json::json!({
        "hook_event_name": event, "session_id": row["session_id"],
        "transcript_path": row["transcript"], "notification_type": "idle_prompt",
        "source": "compact", "trigger": "auto",
    });
    std::fs::write(fixture.root.join("payload.json"), payload.to_string())?;
    let done = fixture.root.join("late-done");
    let script = format!(
        "'{}' hook claude {event} < '{}'\n: > '{}'\n",
        env!("CARGO_BIN_EXE_airship"),
        fixture.root.join("payload.json").display(),
        done.display()
    );
    std::fs::write(fixture.root.join("late.tmp"), script)?;
    std::fs::rename(
        fixture.root.join("late.tmp"),
        fixture.root.join("late-hook"),
    )?;
    let start = Instant::now();
    while !done.exists() {
        if start.elapsed() > Duration::from_secs(10) {
            return Err("late hook was not delivered".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(std::fs::remove_file(done)?)
}

pub(super) const LATE_HOOKS: &str = "@spawn /bin/sh -c 'while cd $AIRSHIP_HOME/..; do if mv late-hook running; then . ./running; fi; sleep 0.05; done'";

#[test]
fn hold_starts_after_the_submitted_prompt_leaves_the_box_and_survives_late_hooks() -> TestResult {
    let (fixture, _) = conversation_with_prompt("late", "claude", "--composer-rows 4", LATE_HOOKS)?;
    let gate = fixture.root.join("home/units/probe/hold-prompt-hook");
    std::fs::write(&gate, "")?;
    let prompt = format!("@draft {}", long_text());
    send(&fixture, &prompt)?;
    send(&fixture, "Second message")?;
    until(&fixture, |row| reached(row, &prompt, "delivered"))?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        for row in [unit(&fixture), listed(&fixture)?] {
            assert_ne!(row["blocked"]["kind"], "input_held", "{row}");
        }
    }
    std::fs::remove_file(gate)?;
    let held = until(&fixture, |row| row["blocked"]["kind"] == "input_held")?;
    for event in ["Notification", "Stop"] {
        late_hook(&fixture, &held, event)?;
        for row in [unit(&fixture), listed(&fixture)?] {
            assert_eq!(row["blocked"], held["blocked"], "{event}: {row}");
        }
    }
    assert_eq!(received(&fixture).len(), 2);
    Ok(())
}

fn screen(fixture: &Fixture) -> TestResult<String> {
    let screen = fixture.tmux(&["capture-pane", "-p"]).ok_or("capture")?;
    Ok(String::from_utf8(screen.stdout)?)
}

fn holds(fixture: &Fixture, sent: &[&str], draft: &str) -> TestResult {
    let held = |row: &Value| row["blocked"]["kind"] == "input_held";
    until(fixture, held)?;
    std::thread::sleep(Duration::from_secs(2));
    until(fixture, held)?;
    assert_eq!(received(fixture)[1..], *sent);
    let screen = screen(fixture)?;
    assert!(screen.contains(draft), "{screen}");
    assert!(!screen.contains("Second message"), "{screen}");
    Ok(())
}

#[test]
fn leftover_a_person_submitted_is_never_submitted_again() -> TestResult {
    let flags = "--paste-torn-ms 1500";
    let (fixture, _) = conversation_with_prompt("resent", "codex", flags, "Review notes")?;
    send(&fixture, "continue")?;
    until(&fixture, |row| reached(row, "continue", "delivery_unknown"))?;
    fixture.tmux(&["send-keys", "Enter"]).ok_or("enter")?;
    until(&fixture, |row| {
        row["activity"] == "idle" && received(&fixture).len() == 2
    })?;
    fixture
        .tmux(&["send-keys", "-l", "continue"])
        .ok_or("type")?;
    until(&fixture, |_| {
        screen(&fixture).is_ok_and(|screen| screen.contains("› continue"))
    })?;
    send(&fixture, "Second message")?;
    holds(&fixture, &["continue"], "› continue")
}

#[test]
fn draft_with_a_blank_first_line_is_never_pasted_onto() -> TestResult {
    let (fixture, _) = conversation_with_prompt("blank", "claude", "", "Review notes")?;
    let draft = "\x1b[200~\nperson text\x1b[201~";
    fixture.tmux(&["send-keys", "-l", draft]).ok_or("type")?;
    until(&fixture, |_| {
        screen(&fixture).is_ok_and(|screen| screen.contains("person text"))
    })?;
    send(&fixture, "Second message")?;
    holds(&fixture, &[], "person text")
}
