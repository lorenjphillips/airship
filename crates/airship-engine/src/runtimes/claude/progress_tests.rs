use super::*;
use crate::{
    delivery::{attachments::REFERENCES, transcript::Window},
    storage::{Error, Result},
};
use std::io::Write;

const SESSION: &str = "12345678-1234-4234-8234-123456789abc";

struct Fixture(std::path::PathBuf);

impl Fixture {
    fn new() -> Result<Self> {
        let name = format!("airship-progress-{}", crate::operations::random_hex(16)?);
        let root = std::env::temp_dir().join(name);
        std::fs::create_dir_all(root.join(SESSION).join("subagents"))?;
        Ok(Self(root))
    }
    fn path(&self) -> std::path::PathBuf {
        self.0.join(format!("{SESSION}.jsonl"))
    }
    fn agent_path(&self, agent: &str, extension: &str) -> std::path::PathBuf {
        let directory = self.0.join(SESSION).join("subagents");
        directory.join(format!("agent-{agent}.{extension}"))
    }
    fn main(&self, records: &[Value]) -> Result<()> {
        append(&self.path(), records)
    }
    fn launch(&self, agent: &str, call: &str) -> Result<()> {
        let meta = json!({"description":"Survey","toolUseId":call}).to_string();
        std::fs::write(self.agent_path(agent, "meta.json"), meta)?;
        self.agent(agent, &[side(1, "user", json!({"content":"Survey it"}))])
    }
    fn agent(&self, agent: &str, records: &[Value]) -> Result<()> {
        append(&self.agent_path(agent, "jsonl"), records)
    }
    fn read(&self, window: Window) -> Result<Value> {
        let snapshot = ReadAdapter::Claude.read_transcript(&self.path(), SESSION, window)?;
        let snapshot = snapshot.project_receipts(ReadAdapter::Claude, SESSION, &[])?;
        Ok(snapshot.page())
    }
    fn follow(&self, page: &Value) -> Result<Value> {
        let cursor = page["cursor"].as_str().ok_or(Error::NotFound)?;
        let next = self.read(Window::Follow(cursor, 50))?;
        assert!(next.get("reset").is_none());
        Ok(next)
    }
    fn forget(&self) -> Result<()> {
        let key = hash(format!("{SESSION}\0{}", self.path().display()).as_bytes());
        let mut sessions = LIVE.lock().map_err(|_| Error::Closed)?;
        sessions.retain(|(known, ..)| *known != key);
        Ok(())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn append(path: &Path, records: &[Value]) -> Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    for record in records {
        writeln!(file, "{record}")?;
    }
    Ok(())
}

fn record(second: u32, kind: &str, message: Value) -> Value {
    let id = format!("{kind}-{second}");
    json!({"type":kind,"sessionId":SESSION,"uuid":id,"timestamp":format!("2026-01-01T00:00:{second:02}Z"),"message":message})
}

fn side(second: u32, kind: &str, message: Value) -> Value {
    let mut record = record(second, kind, message);
    record["isSidechain"] = json!(true);
    record
}

fn prompt(second: u32, text: &str) -> Value {
    record(second, "user", json!({ "content": text }))
}

fn launch(second: u32, call: &str) -> Value {
    let message = json!({"content":[{"type":"tool_use","id":call,"name":"Agent","input":{"description":"Survey","prompt":"Survey it"}}]});
    record(second, "assistant", message)
}

fn returned(second: u32, call: &str, failed: bool) -> Value {
    let message = json!({"content":[{"type":"tool_result","tool_use_id":call,"is_error":failed,"content":"launched"}]});
    record(second, "user", message)
}

fn step(second: u32, command: &str) -> Value {
    let message = json!({"stop_reason":"tool_use","content":[{"type":"tool_use","id":format!("s{second}"),"name":"Bash","input":{"command":command}}]});
    side(second, "assistant", message)
}

fn finish(second: u32) -> Value {
    let message =
        json!({"stop_reason":"end_turn","content":[{"type":"text","text":"Survey complete"}]});
    side(second, "assistant", message)
}

fn usage(second: u32, message: &str, output: u64) -> Value {
    let message = json!({"id":message,"usage":{"input_tokens":9,"output_tokens":output},"content":[{"type":"text","text":message}]});
    record(second, "assistant", message)
}

fn notice(second: u32, agent: &str, status: &str) -> Value {
    let body = format!(
        "<task-notification>\n<task-id>{agent}</task-id>\n<status>{status}</status>\n<summary>Agent {status}</summary>\n</task-notification>"
    );
    let mut record = prompt(second, &body);
    record["origin"] = json!({"kind":"task-notification"});
    record
}

#[test]
fn background_progress_reaches_followers_after_the_call_returned() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.main(&[prompt(0, "go"), launch(1, "a")])?;
    let first = fixture.read(Window::Tail(50))?;
    assert!(first["events"][1]["tool"].get("progress").is_none());

    fixture.launch("one", "a")?;
    fixture.agent("one", &[step(2, "ls")])?;
    fixture.main(&[returned(3, "a", false)])?;
    let running = fixture.follow(&first)?;
    assert_eq!(
        running["events"][0]["tool"]["progress"],
        json!({"steps":1,"latest":"ls","status":"running"})
    );

    fixture.main(&[prompt(4, "meanwhile")])?;
    fixture.agent("one", &[step(5, "make")])?;
    let page = fixture.follow(&running)?;
    let events = page["events"].as_array().ok_or(Error::NotFound)?;
    assert_eq!(events.len(), 2);
    let row = &events[1];
    assert_eq!(row["id"], first["events"][1]["id"]);
    assert_eq!(row["update_only"], true);
    assert_eq!(row["tool"]["status"], "ok");
    assert_eq!(row["tool"]["result"]["text"], "launched");
    assert_eq!(row["tool"]["progress"]["steps"], 2);

    let idle = fixture.follow(&page)?;
    assert_eq!(idle["events"], json!([]));
    assert_eq!(idle["cursor"], page["cursor"]);

    fixture.forget()?;
    assert_eq!(fixture.follow(&page)?["cursor"], page["cursor"]);
    fixture.agent("one", &[finish(6)])?;
    fixture.forget()?;
    let done = fixture.follow(&page)?;
    assert_eq!(
        done["events"][0]["tool"]["progress"],
        json!({"steps":2,"latest":"make","status":"ok"})
    );
    let tail = fixture.read(Window::Tail(50))?;
    assert_eq!(tail["events"].as_array().map(Vec::len), Some(3));
    assert_eq!(tail["events"][1]["tool"], done["events"][0]["tool"]);
    Ok(())
}

#[test]
fn an_agent_that_stops_early_reports_how_it_ended() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.main(&[prompt(0, "go")])?;
    for (agent, call) in [("api", "a"), ("killed", "b"), ("call", "c"), ("esc", "d")] {
        fixture.main(&[launch(1, call)])?;
        fixture.launch(agent, call)?;
        fixture.agent(agent, &[step(2, "ls")])?;
    }
    let mut failure = finish(3);
    failure["isApiErrorMessage"] = json!(true);
    failure["message"]["stop_reason"] = json!("stop_sequence");
    fixture.agent("api", &[failure])?;
    fixture.main(&[returned(3, "b", false), returned(3, "c", true)])?;
    fixture.main(&[notice(4, "killed", "killed")])?;
    let stop = json!({"content":[{"type":"text","text":"[Request interrupted by user]"}]});
    fixture.agent("esc", &[side(4, "user", stop)])?;
    let page = fixture.read(Window::Tail(50))?;
    let status = |row: usize| &page["events"][row]["tool"]["progress"]["status"];
    let expected = ["error", "interrupted", "error", "interrupted"];
    assert_eq!([1, 2, 3, 4].map(status), expected);

    fixture.agent("killed", &[step(5, "resumed")])?;
    let resumed = fixture.follow(&page)?;
    assert_eq!(resumed["events"].as_array().map(Vec::len), Some(1));
    let progress = &resumed["events"][0]["tool"]["progress"];
    assert_eq!(progress["status"], "running");
    Ok(())
}

#[test]
fn older_pages_and_partial_agent_records_keep_progress_exact() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.main(&[prompt(0, "go"), launch(1, "a"), returned(2, "a", false)])?;
    fixture.launch("one", "a")?;
    fixture.agent("one", &[step(3, "ls")])?;
    fixture.main(&[prompt(4, "b"), prompt(5, "c"), prompt(6, "d")])?;
    let tail = fixture.read(Window::Tail(2))?;
    assert_eq!(fixture.follow(&tail)?["events"], json!([]));
    let before = tail["before"].as_str().ok_or(Error::NotFound)?;
    let older = fixture.read(Window::Before(before, 50))?;
    assert_eq!(older["events"][1]["tool"]["progress"]["steps"], 1);
    assert!(older.get("turn_output_tokens").is_none());

    let line = step(7, "make").to_string();
    let (head, rest) = line.split_at(40);
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(fixture.agent_path("one", "jsonl"))?;
    write!(file, "{head}")?;
    assert_eq!(fixture.follow(&tail)?["cursor"], tail["cursor"]);
    writeln!(file, "{rest}")?;
    let update = fixture.follow(&tail)?;
    assert_eq!(update["events"][0]["id"], older["events"][1]["id"]);
    assert_eq!(update["events"][0]["tool"]["progress"]["latest"], "make");
    Ok(())
}

#[test]
fn many_agents_and_pending_rows_stay_bounded() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.main(&[prompt(0, "go")])?;
    for index in 0..FOLLOWED + 3 {
        let call = format!("call-{index}");
        fixture.main(&[launch(1, &call), returned(2, &call, false)])?;
        fixture.launch(&format!("agent{index}"), &call)?;
    }
    for index in 0..32 {
        let mut row = prompt(3, REFERENCES);
        row["uuid"] = json!(format!("reference-{index}"));
        fixture.main(&[row])?;
    }
    let page = fixture.read(Window::Tail(200))?;
    let shown: Vec<_> = (1..=FOLLOWED + 3)
        .map(|row| page["events"][row]["tool"].get("progress").is_some())
        .collect();
    assert_eq!(shown.iter().filter(|shown| **shown).count(), FOLLOWED);
    assert!(!shown[2] && shown[3]);
    let cursor = page["cursor"].as_str().ok_or(Error::NotFound)?;
    assert!(cursor.contains(MARK) && cursor.contains('~'));
    assert!(cursor.len() <= 1024, "{}", cursor.len());
    assert_eq!(fixture.follow(&page)?["cursor"], page["cursor"]);
    Ok(())
}

#[test]
fn nine_sessions_polled_in_turn_keep_their_read_positions() -> Result<()> {
    let fixtures = (0..9).map(|_| Fixture::new()).collect::<Result<Vec<_>>>()?;
    for round in 0..2 {
        for fixture in &fixtures {
            let live = live(&fixture.path(), SESSION).ok_or(Error::Closed)?;
            let offset = live.lock().map_err(|_| Error::Closed)?.tail.offset;
            assert_eq!(offset > 0, round > 0);
            fixture.main(&[prompt(round, "go")])?;
            fixture.read(Window::Tail(1))?;
        }
    }
    Ok(())
}

#[test]
fn turn_output_sums_messages_once_since_the_last_prompt() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.main(&[usage(0, "stray", 7)])?;
    let unknown = fixture.read(Window::Tail(50))?;
    assert!(unknown.get("turn_output_tokens").is_none());
    assert!(!unknown.to_string().contains(MARK));
    fixture.main(&[
        prompt(1, "first"),
        usage(2, "old", 1000),
        prompt(3, "second"),
        usage(4, "one", 40),
        usage(5, "one", 40),
    ])?;
    let page = fixture.follow(&unknown)?;
    assert_eq!(page["turn_output_tokens"], 40);

    let mut agent = usage(6, "agent", 500);
    agent["isSidechain"] = json!(true);
    let mut output = returned(7, "x", false);
    output["message"]["content"][0]["content"] = json!("x".repeat(3 * 1024 * 1024));
    fixture.main(&[
        agent,
        output,
        notice(8, "x", "completed"),
        usage(9, "two", 2),
    ])?;
    assert_eq!(fixture.read(Window::Tail(1))?["turn_output_tokens"], 42);
    fixture.forget()?;
    assert_eq!(fixture.read(Window::Tail(1))?["turn_output_tokens"], 42);

    fixture.main(&[prompt(10, "third")])?;
    assert_eq!(fixture.read(Window::Tail(1))?["turn_output_tokens"], 0);
    std::fs::write(fixture.path(), b"")?;
    fixture.main(&[prompt(11, "new"), usage(12, "three", 3)])?;
    assert_eq!(fixture.read(Window::Tail(1))?["turn_output_tokens"], 3);
    Ok(())
}
