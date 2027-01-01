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

fn acknowledged(reply: &Value) -> TestResult<bool> {
    if reply["ok"] == false
        && reply["error"]["kind"] == "not_ready"
        && reply["error"]["code"] == "runtime_observation_unavailable"
    {
        return Ok(false);
    }
    if reply["ok"] != true {
        return Err(format!("tick failed: {reply}").into());
    }
    if reply["data"]["skipped"] == true {
        return Ok(false);
    }
    if !reply["data"]["actions"].as_array().is_some_and(|actions| {
        actions
            .iter()
            .any(|action| action["unit"] == "local:probe" && action["step"] == "health")
    }) {
        return Err(format!("tick did not check probe: {reply}").into());
    }
    Ok(true)
}

fn tick(fixture: &Fixture) -> TestResult {
    let start = Instant::now();
    loop {
        let reply = fixture.run(&["tick", "--fast"]).ok_or("tick")?;
        if acknowledged(&reply)? {
            return Ok(());
        }
        if start.elapsed() > SETTLE {
            return Err(format!("service did not acknowledge a tick: {reply}").into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn only_skips_and_unavailable_observations_can_delay_a_health_tick() -> TestResult {
    let mut failure =
        json!({"ok":false,"error":{"kind":"not_ready","code":"runtime_observation_unavailable"}});
    assert!(!acknowledged(&failure)?);
    failure["error"]["code"] = json!("not_running");
    assert!(acknowledged(&failure).is_err());
    assert!(!acknowledged(&json!({"ok":true,"data":{"skipped":true}}))?);
    assert!(acknowledged(&json!({"ok":true,"data":{"actions":[]}})).is_err());
    Ok(())
}

fn waits_out_a_compaction(label: &str, with_hook: bool) -> TestResult {
    let (fixture, row) = replied(label, LATE_HOOKS)?;
    send(&fixture, "@work turn")?;
    let turn = until(&fixture, |row| {
        row["activity"] == "working"
            && row["turn_id"].is_string()
            && reached(row, "@work turn", "delivered")
    })?;
    late_hook(&fixture, &row, "PreCompact")?;
    send(&fixture, "After compaction")?;
    for _ in 0..3 {
        tick(&fixture)?;
        let row = unit(&fixture);
        assert_eq!(row["activity"], "working", "{row}");
        assert_eq!(row["turn_active"], true, "{row}");
        assert_eq!(row["queue"]["waiting"]["code"], "compacting", "{row}");
        assert!(reached(&row, "After compaction", "pending"), "{row}");
        assert_eq!(received(&fixture)[1..], ["@work turn"]);
    }
    append(&row, compaction())?;
    if with_hook {
        late_hook(&fixture, &row, "SessionStart")?;
    }
    held(&fixture, "After compaction")?;
    signal(&fixture, "step")?;
    let taken = |row: &Value| {
        row["observation_complete"] == true && reached(row, "After compaction", "delivered")
    };
    let delivered = until(&fixture, taken)?;
    assert_eq!(delivered["activity"], "working", "{delivered}");
    assert_eq!(delivered["turn_active"], true, "{delivered}");
    assert_eq!(delivered["session_id"], turn["session_id"], "{delivered}");
    assert_eq!(delivered["turn_id"], turn["turn_id"], "{delivered}");
    assert!(delivered["queue"]["waiting"].is_null(), "{delivered}");
    tick(&fixture)?;
    assert_eq!(received(&fixture)[1..], ["@work turn", "After compaction"]);
    Ok(())
}

#[test]
fn a_message_waits_out_a_compaction_during_a_turn_and_reaches_that_turn() -> TestResult {
    waits_out_a_compaction("compact-turn", true)
}

#[test]
fn a_compaction_whose_last_hook_was_lost_still_releases_the_message() -> TestResult {
    waits_out_a_compaction("compact-lost", false)
}
