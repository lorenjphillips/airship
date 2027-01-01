use super::*;
use crate::{delivery::transcript::Window, runtimes::ReadAdapter};
use std::io::Write;

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
const SESSION: &str = "12345678-1234-4234-8234-123456789abc";

struct Session(std::path::PathBuf);

impl Session {
    fn new() -> Result<Self> {
        let name = crate::operations::random_hex(16)?;
        let root = std::env::temp_dir().join(format!("airship-live-{name}"));
        std::fs::create_dir(&root)?;
        std::fs::write(root.join("session.jsonl"), "")?;
        Ok(Self(root))
    }
    fn append(&self, record: &Value) -> Result {
        let path = self.0.join("session.jsonl");
        let mut file = std::fs::OpenOptions::new().append(true).open(path)?;
        Ok(writeln!(file, "{record}")?)
    }
    fn tail(&self, count: usize) -> Result<Snapshot> {
        let path = self.0.join("session.jsonl");
        Ok(ReadAdapter::Claude.read_transcript(&path, SESSION, Window::Tail(count))?)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn tool(call: &str) -> Value {
    json!({"tool_use_id":call,"tool_name":"Bash","tool_input":{"command":"x".repeat(20_000)}})
}

fn row(kind: &str, id: &str, ts: &str, content: Value) -> Value {
    json!({"type":kind,"sessionId":SESSION,"uuid":id,"timestamp":ts,"message":{"content":[content]}})
}

fn calls(overlay: &mut Overlay, now: Instant) -> Vec<String> {
    let shown = overlay.shown(now);
    let tools = shown["tools"].as_array().into_iter().flatten();
    tools
        .map(|row| string(&row["tool"]["call_id"]).to_owned())
        .collect()
}

#[test]
fn a_recorded_turn_hands_over_to_its_transcript_without_duplicates() -> Result {
    let lines = include_str!("../../../tests/fixtures/runtimes/live/claude.jsonl").lines();
    let lines = lines.map(serde_json::from_str::<Value>);
    let lines = lines.collect::<std::result::Result<Vec<_>, _>>()?;
    for (lag, open) in [(0, 0), (1, 1), (3, 3), (30, 4)] {
        let (now, session) = (Instant::now(), Session::new()?);
        let mut overlay = Overlay::new(SESSION);
        let (mut waiting, mut started) = (VecDeque::new(), 0);
        let mut starts = std::collections::BTreeMap::new();
        for line in &lines {
            let hook = &line["hook"];
            if line["row"].is_object() {
                waiting.push_back(&line["row"]);
            } else if ends(string(&hook["hook_event_name"])) {
                overlay.end();
            } else {
                assert!(super::starts(string(&hook["hook_event_name"])));
                overlay.start(hook, now);
            }
            while waiting.len() > lag {
                session.append(waiting.pop_front().ok_or("row")?)?;
                overlay.commit(&session.tail(1)?);
            }
            let shown = overlay.shown(now);
            let committed = session.tail(200)?.page();
            let committed = committed["events"].as_array().ok_or("events")?;
            for start in shown["tools"].as_array().ok_or("tools")? {
                assert!(committed.iter().all(|event| event["id"] != start["id"]));
                assert_eq!(start["tool"]["status"], "running");
                starts.insert(string(&start["id"]).to_owned(), start.clone());
            }
            for event in committed {
                if let Some(mut start) = starts.remove(string(&event["id"])) {
                    start["ts"] = event["ts"].clone();
                    assert_eq!(&start, event);
                }
            }
            started = started.max(calls(&mut overlay, now).len());
        }
        assert!(calls(&mut overlay, now).is_empty(), "lag {lag}");
        assert_eq!(started, open, "lag {lag}");
    }
    Ok(())
}

#[test]
fn a_short_page_settles_every_call_the_file_already_holds() -> Result {
    let (now, session) = (Instant::now(), Session::new()?);
    let (past, future) = ("2020-01-01T00:00:00Z", "2099-01-01T00:00:00Z");
    let text = |text: &str| json!({"type":"text","text":text});
    let mut overlay = Overlay::new(SESSION);
    for call in ["finished", "earlier", "open"] {
        overlay.start(&tool(call), now);
    }
    let call = |id: &str| json!({"type":"tool_use","id":id,"name":"Bash","input":{}});
    session.append(&row("assistant", "finished", past, call("finished")))?;
    for index in 0..SEEN_LIMIT + 10 {
        session.append(&row("user", &format!("p{index}"), past, text("next")))?;
    }
    let page = session.tail(1)?;
    assert_eq!(page.events.len(), 1);
    overlay.commit(&page);
    assert_eq!(calls(&mut overlay, now), ["earlier", "open"]);

    session.append(&row("assistant", "late", past, call("late")))?;
    overlay.commit(&session.tail(1)?);
    overlay.start(&tool("late"), now);
    assert_eq!(calls(&mut overlay, now), ["earlier", "open"]);

    let notice = text("[Request interrupted by user for tool use]");
    session.append(&row("user", "old stop", past, notice.clone()))?;
    overlay.commit(&session.tail(1)?);
    assert_eq!(calls(&mut overlay, now), ["earlier", "open"]);
    session.append(&row("user", "stop", future, notice))?;
    overlay.commit(&session.tail(1)?);
    assert!(calls(&mut overlay, now).is_empty());

    for (at, left) in [(past, 1), (future, 0)] {
        overlay.start(&tool("out of the window"), now);
        let long = "y".repeat(300 * 1024);
        for index in 0..5 {
            session.append(&row("assistant", &format!("{at}{index}"), at, text(&long)))?;
        }
        overlay.commit(&session.tail(1)?);
        assert_eq!(calls(&mut overlay, now).len(), left, "{at}");
    }
    Ok(())
}

#[test]
fn bounds_drop_the_oldest_silence_expires_and_agents_are_ignored() {
    let now = Instant::now();
    let mut overlay = Overlay::new(SESSION);
    for index in 0..TOOL_LIMIT + 2 {
        overlay.start(&tool(&format!("call-{index}")), now);
    }
    let mut agent = tool("inside an agent");
    agent["agent_id"] = json!("agent-fixture");
    overlay.start(&agent, now);
    let open = calls(&mut overlay, now);
    assert_eq!(open.len(), TOOL_LIMIT);
    assert_eq!(open[0], "call-2");
    assert!(overlay.shown(now).to_string().len() < 400 * 1024);

    overlay.start(&tool("later"), now + IDLE_LIMIT / 2);
    assert_eq!(calls(&mut overlay, now + IDLE_LIMIT), ["later"]);
    assert!(calls(&mut overlay, now + IDLE_LIMIT * 2).is_empty());
}
