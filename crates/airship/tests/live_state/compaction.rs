use super::{
    composer::{LATE_HOOKS, late_hook, reached, received, send, until},
    mid_turn::{held, signal},
    refresh::conversation_with_prompt,
    *,
};
use serde_json::json;
use std::{
    io::Write,
    time::{SystemTime, UNIX_EPOCH},
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn append(row: &Value, records: Vec<Value>) -> TestResult {
    let mut body = String::new();
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
    for (index, mut record) in records.into_iter().enumerate() {
        record["sessionId"] = row["session_id"].clone();
        record["timestamp"] = json!(now);
        if record["uuid"].is_null() {
            record["uuid"] = json!(format!("{}-{index}", record["type"]));
        }
        body.push_str(&format!("{record}\n"));
    }
    let path = row["transcript"].as_str().ok_or("transcript")?;
    let mut file = std::fs::OpenOptions::new().append(true).open(path)?;
    Ok(file.write_all(body.as_bytes())?)
}

fn replied(label: &str, prompt: &str) -> TestResult<(Fixture, Value)> {
    let (fixture, row) = conversation_with_prompt(label, "claude", "", prompt)?;
    let state = fixture.root.join("home/units/probe/stub-state.json");
    wait_until("the first reply", || {
        let state = std::fs::read(&state).unwrap_or_default();
        serde_json::from_slice::<Value>(&state)
            .is_ok_and(|state| state["received"] == 1 && state["status"] == "idle")
    })?;
    Ok((fixture, row))
}

fn long_turn() -> Vec<Value> {
    let mut records = vec![json!({"type":"user","message":{"content":"Long task"}})];
    for step in 0..1100 {
        records.push(json!({"type":"assistant","uuid":format!("call-{step}"),"requestId":format!("request-{step}"),"message":{"id":format!("message-{step}"),"stop_reason":"tool_use","usage":{"input_tokens":1},"content":[{"type":"tool_use","id":format!("tool-{step}"),"name":"Read","input":{}}]}}));
        records.push(json!({"type":"user","uuid":format!("result-{step}"),"message":{"content":[{"type":"tool_result","tool_use_id":format!("tool-{step}"),"content":"done"}]}}));
    }
    records.push(json!({"type":"assistant","uuid":"end","message":{"stop_reason":"end_turn","content":[{"type":"text","text":"Task finished"}]}}));
    records
}

fn compaction() -> Vec<Value> {
    vec![
        json!({"type":"system","subtype":"compact_boundary","content":"Conversation compacted","compactMetadata":{"trigger":"auto","preTokens":1000}}),
        json!({"type":"user","isCompactSummary":true,"isVisibleInTranscriptOnly":true,"message":{"role":"user","content":"This session is being continued from a previous conversation."}}),
        json!({"type":"attachment","attachment":{"type":"file"}}),
        json!({"type":"system","subtype":"informational","content":"Synthetic notice"}),
        json!({"type":"last-prompt","lastPrompt":"Long task"}),
    ]
}

fn delivered_once(fixture: &Fixture) -> TestResult {
    send(fixture, "After compaction")?;
    until(fixture, |row| reached(row, "After compaction", "delivered"))?;
    ready(fixture)?;
    assert_eq!(received(fixture)[1..], ["After compaction"]);
    Ok(())
}

#[test]
fn a_message_reaches_a_conversation_compacted_while_idle_exactly_once() -> TestResult {
    let (fixture, row) = replied("compact", LATE_HOOKS)?;
    append(&row, long_turn())?;
    late_hook(&fixture, &row, "PreCompact")?;
    append(&row, compaction())?;
    late_hook(&fixture, &row, "SessionStart")?;
    delivered_once(&fixture)
}

#[test]
fn a_restarted_service_delivers_to_a_conversation_already_compacted() -> TestResult {
    let (mut fixture, row) = replied("recompact", "Review notes")?;
    fixture.children[0].kill()?;
    fixture.children[0].wait()?;
    append(&row, long_turn())?;
    append(&row, compaction())?;
    let marked = rusqlite::Connection::open(fixture.root.join("home/state/control.sqlite3"))?
        .execute(
            "UPDATE runtime_observations SET data=json_set(data,'$.degraded',?1)",
            ["transcript state bound reached; reconciliation required"],
        )?;
    assert_eq!(marked, 1);
    fixture.serve()?;
    delivered_once(&fixture)
}

fn signal_service(fixture: &Fixture, signal: &str) -> TestResult {
    let service = fixture.children[0].id().to_string();
    let sent = Command::new("kill").args([signal, &service]).status()?;
    sent.success().then_some(()).ok_or("signal".into())
}

fn waits_out_a_compaction(label: &str, lost: bool) -> TestResult {
    let (fixture, row) = replied(label, LATE_HOOKS)?;
    send(&fixture, "@work turn")?;
    until(&fixture, |row| {
        row["activity"] == "working" && reached(row, "@work turn", "delivered")
    })?;
    late_hook(&fixture, &row, "PreCompact")?;
    send(&fixture, "After compaction")?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(2) {
        let row = unit(&fixture);
        assert_eq!(row["activity"], "working", "{row}");
        assert!(reached(&row, "After compaction", "pending"), "{row}");
    }
    append(&row, compaction())?;
    if lost {
        signal_service(&fixture, "-STOP")?;
    }
    let hook = late_hook(&fixture, &row, "SessionStart");
    if lost {
        signal_service(&fixture, "-CONT")?;
    }
    hook?;
    held(&fixture, "After compaction")?;
    signal(&fixture, "step")?;
    let taken = |row: &Value| reached(row, "After compaction", "delivered");
    assert_eq!(until(&fixture, taken)?["activity"], "working");
    assert_eq!(received(&fixture)[1..], ["@work turn", "After compaction"]);
    Ok(())
}

#[test]
fn a_message_waits_out_a_compaction_during_a_turn_and_reaches_that_turn() -> TestResult {
    waits_out_a_compaction("compact-turn", false)
}

#[test]
fn a_compaction_whose_last_hook_was_lost_still_releases_the_message() -> TestResult {
    waits_out_a_compaction("compact-lost", true)
}
