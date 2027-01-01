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

    fixture.agent("agent10", &[finish(4)])?;
    fixture.main(&[launch(5, "late")])?;
    fixture.launch("late", "late")?;
    let crowded = fixture.follow(&page)?;
    let events = crowded["events"].as_array().ok_or(Error::NotFound)?;
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["tool"]["progress"]["status"], "running");
    assert_eq!(events[1]["id"], page["events"][11]["id"]);
    assert_eq!(events[1]["tool"]["progress"]["status"], "ok");
    assert_eq!(fixture.follow(&crowded)?["events"], json!([]));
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

#[test]
fn a_row_sent_without_progress_gets_it_once_the_file_is_readable() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.main(&[prompt(0, "go"), launch(1, "a")])?;
    fixture.launch("one", "a")?;
    fixture.agent("one", &[step(2, "ls"), finish(3)])?;
    let first = fixture.read(Window::Tail(50))?;
    assert_eq!(first["events"][1]["tool"]["progress"]["status"], "ok");

    let (file, away) = (fixture.agent_path("one", "jsonl"), fixture.0.join("away"));
    std::fs::rename(&file, &away)?;
    fixture.main(&[returned(4, "a", false)])?;
    let bare = fixture.follow(&first)?;
    assert_eq!(bare["events"][0]["id"], first["events"][1]["id"]);
    assert!(bare["events"][0]["tool"].get("progress").is_none());

    std::fs::rename(&away, &file)?;
    let restored = fixture.follow(&bare)?;
    let progress = &restored["events"][0]["tool"]["progress"];
    assert_eq!(progress, &first["events"][1]["tool"]["progress"]);
    assert_eq!(fixture.follow(&restored)?["events"], json!([]));
    Ok(())
}

#[test]
fn a_running_agent_outlives_newer_finished_ones_after_a_cold_start() -> Result<()> {
    for large in [0..0, 0..4, FOLLOWED - 1..FOLLOWED + 3] {
        let fixture = Fixture::new()?;
        fixture.main(&[prompt(0, "go"), launch(1, "old"), returned(2, "old", false)])?;
        fixture.launch("old", "old")?;
        for index in 0..FOLLOWED + 3 {
            let call = format!("call-{index}");
            fixture.main(&[launch(1, &call), returned(2, &call, false)])?;
            fixture.launch(&call, &call)?;
            let size = usize::from(large.contains(&index)) * 3 * 1024 * 1024;
            fixture.agent(&call, &[step(3, &"x".repeat(size)), finish(4)])?;
        }
        fixture.main(&[prompt(5, "meanwhile")])?;
        let mut page = fixture.read(Window::Tail(1))?;
        if !large.is_empty() {
            let live = live(&fixture.path(), SESSION).ok_or(Error::Closed)?;
            let live = live.lock().map_err(|_| Error::Closed)?;
            assert!(live.unread);
            assert_eq!(live.tasks.len(), FOLLOWED + 4);
            let followed = live.followed().contains(&live.tasks[0].id);
            assert_eq!(followed, large.start == 0);
        }
        for _ in 0..2 {
            page = fixture.follow(&page)?;
        }
        fixture.agent("old", &[step(6, "make")])?;
        let update = fixture.follow(&page)?;
        let events = update["events"].as_array().ok_or(Error::NotFound)?;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["tool"]["progress"]["latest"], "make");
    }
    Ok(())
}

#[test]
fn progress_gets_only_the_time_the_page_read_left() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut output = returned(2, "x", false);
    output["message"]["content"][0]["content"] = json!("x".repeat(PENDING as usize));
    fixture.main(&[prompt(0, "go"), usage(1, "one", 40), output, launch(3, "a")])?;
    fixture.launch("one", "a")?;
    let window = Window::Tail(1);
    let mut late = ReadAdapter::Claude.read_transcript(&fixture.path(), SESSION, window)?;
    let cursor = late.cursor.as_deref().ok_or(Error::NotFound)?;
    let cursor = cursor.split(MARK).next().map(str::to_owned);
    late.events[0]["tool"]["progress"].take();
    (late.cursor, late.turn_output_tokens) = (cursor, None);
    late.started = late.started.checked_sub(BUDGET).ok_or(Error::NotFound)?;
    fixture.forget()?;
    attach(&fixture.path(), SESSION, None, &mut late);
    let late = late.page();
    assert_eq!(late["events"][0]["tool"]["progress"], Value::Null);
    assert!(late.get("turn_output_tokens").is_none());

    let caught_up = fixture.follow(&late)?;
    let progress = &caught_up["events"][0]["tool"]["progress"];
    assert_eq!(progress["status"], "running");
    assert_eq!(caught_up["turn_output_tokens"], 40);
    Ok(())
}

#[test]
fn unmatched_metadata_is_read_again_only_after_the_directory_changes() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.main(&[prompt(0, "go"), launch(1, "a"), prompt(2, "next")])?;
    fixture.launch("one", "a")?;
    let meta = fixture.agent_path("one", "meta.json");
    let linked = std::fs::read(&meta)?;
    std::fs::write(&meta, "{}")?;
    let directory = File::open(fixture.0.join(SESSION).join("subagents"))?;
    directory.set_modified(SystemTime::now() - 2 * SETTLED)?;
    let page = fixture.read(Window::Tail(1))?;
    std::fs::write(&meta, linked)?;
    assert_eq!(fixture.follow(&page)?["events"], json!([]));

    directory.set_modified(SystemTime::now() - SETTLED)?;
    let found = fixture.follow(&page)?;
    assert_eq!(found["events"][0]["tool"]["progress"]["status"], "running");
    Ok(())
}

#[test]
fn paging_back_keeps_the_read_positions_of_live_agents() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.main(&[prompt(0, "go"), launch(1, "older"), launch(2, "a")])?;
    fixture.launch("older", "older")?;
    fixture.launch("one", "a")?;
    fixture.agent("one", &[step(3, "ls")])?;
    let tail = fixture.read(Window::Tail(1))?;
    let before = tail["before"].as_str().ok_or(Error::NotFound)?;
    let older = fixture.read(Window::Before(before, 1))?;
    assert_eq!(older["events"][0]["tool"]["progress"]["steps"], 0);
    let path = fixture.agent_path("one", "jsonl");
    let changed = std::fs::read_to_string(&path)?.replace("\"ls\"", "\"rm\"");
    std::fs::write(&path, changed)?;
    assert_eq!(fixture.follow(&tail)?["events"], json!([]));
    Ok(())
}

#[test]
fn one_record_with_many_launches_stays_within_the_task_limit() {
    let mut live = Live::starting(SESSION, 0, PENDING);
    for index in 0..u32::try_from(TASKS).unwrap_or(0) / 10 + 2 {
        let mut many = launch(index, "x");
        many["message"]["content"] = (0..10)
            .map(|call| launch(0, &format!("{index}-{call}"))["message"]["content"][0].clone())
            .collect();
        live.observe(&many, u64::from(index));
    }
    assert_eq!(live.tasks.len(), TASKS);
    assert!(live.tasks.back().is_some_and(|task| task.start == 26));
}

#[test]
fn every_reader_gets_the_last_status_of_an_agent_that_gave_way() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.main(&[prompt(0, "go")])?;
    for index in 0..FOLLOWED {
        let call = format!("call-{index}");
        fixture.main(&[launch(1, &call), returned(2, &call, false)])?;
        fixture.launch(&call, &call)?;
    }
    let page = fixture.read(Window::Tail(200))?;
    fixture.agent("call-10", &[finish(4)])?;
    fixture.main(&[notice(4, "call-11", "killed")])?;
    for call in ["late", "later"] {
        fixture.main(&[launch(5, call)])?;
        fixture.launch(call, call)?;
    }
    let first = fixture.follow(&page)?;
    let path = fixture.agent_path("call-10", "jsonl");
    std::fs::rename(&path, fixture.0.join("away"))?;
    let notices = (0..NOTICES).map(|_| notice(6, "other", "completed"));
    fixture.main(&notices.collect::<Vec<_>>())?;
    let unchanged = fixture.follow(&first)?;
    let marks = [&first, &unchanged].map(|page| string(&page["cursor"]).split_once(MARK));
    assert_eq!(marks[0].map(|mark| mark.1), marks[1].map(|mark| mark.1));
    let second = fixture.follow(&page)?;
    for reader in [&first, &second] {
        let events = reader["events"].as_array().ok_or(Error::NotFound)?;
        for (row, status) in [(11, "ok"), (12, "interrupted")] {
            let id = &page["events"][row]["id"];
            let event = events.iter().find(|event| event["id"] == *id);
            let event = event.ok_or(Error::NotFound)?;
            assert_eq!(event["tool"]["progress"]["status"], status);
        }
    }

    fixture.agent("call-11", &[step(7, "resumed")])?;
    let tail = fixture.read(Window::Tail(1))?;
    let before = tail["before"].as_str().ok_or(Error::NotFound)?;
    fixture.read(Window::Before(before, 200))?;
    fixture.agent("call-0", &[finish(8)])?;
    fixture.follow(&tail)?;
    fixture.agent("call-11", &[finish(9)])?;
    let resumed = fixture.follow(&page)?;
    let events = resumed["events"].as_array().ok_or(Error::NotFound)?;
    let id = &page["events"][12]["id"];
    let event = events.iter().find(|event| event["id"] == *id);
    assert_eq!(
        event.ok_or(Error::NotFound)?["tool"]["progress"]["status"],
        "ok"
    );
    Ok(())
}
