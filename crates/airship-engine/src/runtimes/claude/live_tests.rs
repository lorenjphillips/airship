use super::*;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
const SESSION: &str = "12345678-1234-4234-8234-123456789abc";

fn recorded() -> Result<Vec<Value>> {
    include_str!("../../../tests/fixtures/runtimes/live/claude.jsonl")
        .lines()
        .map(|line| Ok(serde_json::from_str(line)?))
        .collect()
}

fn hook(overlay: &mut Overlay, payload: &Value, now: Instant) {
    let event = string(&payload["hook_event_name"]);
    if ends(event) {
        overlay.end(payload, now);
    } else {
        assert!(starts(event));
        overlay.update(event, payload, now);
    }
}

fn tool(call: &str, input: Value) -> Value {
    json!({"tool_use_id":call,"tool_name":"Bash","tool_input":input})
}

fn delta(message: &str, index: u64, text: &str) -> Value {
    json!({"message_id":message,"index":index,"final":false,"delta":text})
}

fn calls(shown: &Value) -> Vec<&str> {
    let tools = shown["tools"].as_array().into_iter().flatten();
    tools.map(|row| string(&row["tool"]["call_id"])).collect()
}

#[test]
fn a_recorded_turn_hands_over_to_its_transcript_without_duplicates() -> Result {
    let lines = recorded()?;
    for (lag, open) in [(0, 0), (1, 1), (3, 3), (30, 4)] {
        let now = Instant::now();
        let mut overlay = Overlay::new(SESSION);
        let mut parser = Parser::for_transcript(SESSION);
        let (mut waiting, mut committed) = (VecDeque::new(), Vec::new());
        let (mut started, mut previewed, mut starts) = (0, 0, BTreeMap::new());
        for line in &lines {
            if line["row"].is_object() {
                waiting.push_back(&line["row"]);
            } else {
                hook(&mut overlay, &line["hook"], now);
                if line["hook"]["hook_event_name"] == "Stop" {
                    assert_eq!(overlay.shown(now), json!({"tools":[]}));
                }
            }
            while waiting.len() > lag {
                let record = waiting.pop_front().ok_or("row")?;
                let events = parser.feed(record, 0);
                let events = events.iter().map(serde_json::to_value);
                let events = events.collect::<std::result::Result<Vec<_>, _>>()?;
                overlay.commit(&events);
                for mut event in events.iter().cloned() {
                    if let Some(started) = starts.remove(string(&event["id"])) {
                        bound(&mut event, false);
                        event["ts"] = Value::Null;
                        assert_eq!(started, event);
                    }
                }
                committed.extend(events);
            }
            let shown = overlay.shown(now);
            for row in shown["tools"].as_array().ok_or("tools")? {
                assert!(committed.iter().all(|event| event["id"] != row["id"]));
                assert_eq!(row["tool"]["status"], "running");
                assert_ne!(row["tool"]["call_id"], "toolu_fixture08");
                let mut start = row.clone();
                start["ts"] = Value::Null;
                starts.insert(string(&row["id"]).to_owned(), start);
            }
            started = started.max(calls(&shown).len());
            if let Some(text) = shown["reply"]["text"].as_str() {
                previewed = previewed.max(text.len());
                let mut replies = committed
                    .iter()
                    .filter(|event| event["kind"] == "assistant");
                assert!(!replies.any(|event| string(&event["text"]).contains(text.trim())));
            }
        }
        assert_eq!(overlay.shown(now), json!({"tools":[]}), "lag {lag}");
        assert_eq!(started, open, "lag {lag}");
        assert!(previewed > 900, "lag {lag}: {previewed}");
    }
    Ok(())
}

#[test]
fn bounds_drop_the_oldest_and_silence_expires() {
    let now = Instant::now();
    let mut overlay = Overlay::new(SESSION);
    for index in 0..TOOL_LIMIT + 2 {
        let input = json!({"command":"x".repeat(20_000)});
        overlay.update("PreToolUse", &tool(&format!("call-{index}"), input), now);
    }
    let shown = overlay.shown(now);
    assert_eq!(calls(&shown).len(), TOOL_LIMIT);
    assert_eq!(calls(&shown)[0], "call-2");
    assert!(shown.to_string().len() < 400 * 1024);

    let later = now + IDLE_LIMIT / 2;
    let line = format!("{}é\n", "y".repeat(1021));
    for index in 0..70 {
        overlay.update("MessageDisplay", &delta("long", index, &line), later);
    }
    let shown = overlay.shown(later);
    let text = string(&shown["reply"]["text"]);
    assert!(text.len() <= REPLY_LIMIT && text.len() > REPLY_LIMIT - 4);
    assert_eq!(shown["reply"]["truncated"], true);

    let shown = overlay.shown(now + IDLE_LIMIT);
    assert!(calls(&shown).is_empty() && shown["reply"].is_object());
    assert_eq!(overlay.shown(later + IDLE_LIMIT), json!({"tools":[]}));
}

#[test]
fn reordered_late_and_interrupted_updates_never_linger() {
    let now = Instant::now();
    let mut overlay = Overlay::new(SESSION);
    for (index, text) in [(0, "one\n"), (2, "three"), (1, "two\n"), (1, "two\n")] {
        overlay.update("MessageDisplay", &delta("m1", index, text), now);
    }
    assert_eq!(overlay.shown(now)["reply"]["text"], "one\ntwo\nthree");
    overlay.update("MessageDisplay", &delta("m2", 4, "missed start"), now);
    assert_eq!(overlay.shown(now)["reply"]["message_id"], "m1");

    overlay.update("PreToolUse", &tool("call", json!({})), now);
    let notice =
        json!({"id":"stop","kind":"notice","text":"[Request interrupted by user for tool use]"});
    let prompt = json!({"id":"next","kind":"user","text":"go on"});
    overlay.commit(&[notice.clone(), prompt]);
    assert_eq!(calls(&overlay.shown(now)), ["call"]);
    overlay.commit(&[json!({"id":"again","kind":"notice","text":notice["text"]})]);
    assert_eq!(overlay.shown(now), json!({"tools":[]}));

    overlay.end(&json!({"prompt_id":"p1"}), now);
    let mut late = delta("m3", 0, "late");
    late["prompt_id"] = json!("p1");
    overlay.update("MessageDisplay", &late, now);
    assert_eq!(overlay.shown(now), json!({"tools":[]}));
    late["prompt_id"] = json!("p2");
    overlay.update("MessageDisplay", &late, now);
    assert_eq!(overlay.shown(now)["reply"]["text"], "late");
    overlay.end(&json!({}), now);
    overlay.update("PreToolUse", &tool("unnamed turn", json!({})), now);
    assert_eq!(calls(&overlay.shown(now)), ["unnamed turn"]);
}
