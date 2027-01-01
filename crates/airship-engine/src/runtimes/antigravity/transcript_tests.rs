use super::transcript::{beside, path};
use crate::{
    delivery::transcript::Window,
    runtimes::ReadAdapter,
    storage::{Error, Result},
};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

const SESSION: &str = "synthetic-conversation";

struct Fixture(PathBuf);

impl Fixture {
    fn new(records: &[Value]) -> Result<Self> {
        let root = std::env::temp_dir().join(format!(
            "airship-agy-chat-{}",
            crate::operations::random_hex(12)?
        ));
        let fixture = Self(root);
        fs::create_dir_all(fixture.logs(SESSION))?;
        fixture.append(records)?;
        Ok(fixture)
    }
    fn logs(&self, session: &str) -> PathBuf {
        self.0
            .join("antigravity-cli/brain")
            .join(session)
            .join(".system_generated/logs")
    }
    fn file(&self) -> PathBuf {
        self.logs(SESSION).join("transcript_full.jsonl")
    }
    fn append(&self, records: &[Value]) -> Result<()> {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.file())?;
        for record in records {
            writeln!(file, "{record}")?;
        }
        Ok(())
    }
    fn read(&self, window: Window) -> Result<Value> {
        let path = ReadAdapter::Antigravity
            .retained_transcript(&self.0, Path::new("/fixture"), SESSION)?
            .ok_or(Error::NotFound)?;
        Ok(ReadAdapter::Antigravity
            .read_transcript(&path, SESSION, window)?
            .page())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn record(step: u64, kind: &str, source: &str, fields: Value) -> Value {
    let mut record = json!({"step_index":step,"type":kind,"source":source,"status":"DONE","created_at":"2026-01-01T00:00:00Z"});
    for (key, value) in fields.as_object().into_iter().flatten() {
        record[key] = value.clone();
    }
    record
}

fn user(step: u64, text: &str) -> Value {
    let content = json!({"content":format!("<USER_REQUEST>\n{text}\n</USER_REQUEST>")});
    record(step, "USER_INPUT", "USER_EXPLICIT", content)
}

fn model(step: u64, fields: Value) -> Value {
    let mut record = record(step, "PLANNER_RESPONSE", "MODEL", fields);
    record["model"] = json!("fixture-model");
    record
}

fn command(text: &str) -> Value {
    json!({"name":"run_command","args":{"CommandLine":json!(text).to_string(),"WaitMsBeforeAsync":"500"}})
}

fn result(step: u64, fields: Value) -> Value {
    record(step, "GENERIC", "MODEL", fields)
}

fn background(step: u64, task: &str) -> Value {
    let content = format!("Tool is running as a background task with task id: {task}\nLog: output");
    result(step, json!({"status":"RUNNING","content":content}))
}

fn notice(step: u64, sender: &str, text: &str) -> Value {
    let content = format!(
        "The following is a <SYSTEM_MESSAGE> not sent by the user.\n<SYSTEM_MESSAGE>\n[Message] timestamp=2026-01-01T00:00:00Z sender={sender} priority=high content={text}\n</SYSTEM_MESSAGE>"
    );
    record(step, "SYSTEM_MESSAGE", "SYSTEM", json!({"content":content}))
}

fn rows(page: &Value) -> Vec<&Value> {
    page["events"].as_array().into_iter().flatten().collect()
}

fn summary(page: &Value) -> Vec<(&str, &str)> {
    rows(page)
        .into_iter()
        .map(|event| {
            let text = match event["kind"].as_str() {
                Some("tool") => &event["tool"]["status"],
                _ => &event["text"],
            };
            (
                event["kind"].as_str().unwrap_or_default(),
                text.as_str().unwrap_or_default(),
            )
        })
        .collect()
}

fn cursor(page: &Value) -> Result<&str> {
    page["cursor"].as_str().ok_or(Error::NotFound)
}

#[test]
fn a_session_maps_to_chat_events_and_a_background_command_finishes() -> Result<()> {
    let fixture = Fixture::new(&[
        user(0, "List the files"),
        model(
            1,
            json!({"thinking":"Plan the listing","content":"Listing now","tool_calls":[
                {"name":"run_command","args":{"CommandLine":"\"sleep 20; ls\"","toolAction":"\"Running\"","toolSummary":"\"Directory listing\""}}
            ]}),
        ),
        background(2, "synthetic/task-2"),
        model(3, json!({"content":"Waiting"})),
        notice(4, "synthetic/other", "Task id \"synthetic/other\" finished"),
    ])?;
    let running = fixture.read(Window::Tail(20))?;
    assert_eq!(
        summary(&running),
        [
            ("user", "List the files"),
            ("thinking", "Plan the listing"),
            ("assistant", "Listing now"),
            ("tool", "running"),
            ("assistant", "Waiting"),
            ("notice", "Task id \"synthetic/other\" finished"),
        ]
    );
    let call = rows(&running)[3];
    assert_eq!(call["tool"]["title"], "Directory listing");
    assert_eq!(call["tool"]["category"], "shell");
    assert_eq!(call["tool"]["input"]["CommandLine"], "sleep 20; ls");
    assert_eq!(call["ts"], 1_767_225_600.0);
    assert_eq!(rows(&running)[2]["model"], "fixture-model");

    let failed = "Task id \"synthetic/task-2\" finished with result:\nThe command exited with code 3.\nfailed";
    let overloaded = json!({"error":"Model overloaded"});
    fixture.append(&[
        notice(5, "synthetic/task-2", failed),
        record(6, "ERROR_MESSAGE", "SYSTEM", overloaded),
    ])?;
    let delta = fixture.read(Window::Follow(cursor(&running)?, 20))?;
    assert!(delta.get("reset").is_none());
    let updated = rows(&delta);
    assert_eq!(updated.len(), 3);
    assert_eq!(updated[0]["id"], call["id"]);
    assert_eq!(updated[0]["tool"]["status"], "error");
    assert_eq!(updated[0]["tool"]["result"]["exit"], 3);
    assert_eq!(updated[2]["text"], "Model overloaded");
    let whole = fixture.read(Window::Tail(20))?;
    assert_eq!(rows(&whole)[3]["tool"], updated[0]["tool"]);
    Ok(())
}

#[test]
fn parallel_results_pair_by_step_and_unpaired_results_keep_their_own_row() -> Result<()> {
    let fixture = Fixture::new(&[
        result(0, json!({"content":"before any call"})),
        model(
            1,
            json!({"tool_calls":[command("first"),{"name":"read_file","args":{"AbsolutePath":"\"/fixture/a\""}},command("third")]}),
        ),
        result(3, json!({"status":"ERROR","error":"invalid path"})),
        result(2, json!({"content":"one","exit_code":0})),
        user(5, "queued"),
        result(4, json!({"content":"three","exit_code":2})),
        result(6, json!({"content":"extra"})),
        model(7, json!({"tool_calls":[command("abandoned")]})),
        model(8, json!({"tool_calls":[command("next")]})),
        result(9, json!({"content":"done"})),
        result(10, json!({"content":"late"})),
        model(
            11,
            json!({"tool_calls":[command("open"),command("answered")]}),
        ),
        result(13, json!({"content":"two"})),
        result(13, json!({"content":"again"})),
        result(19, json!({"content":"outside"})),
        model(20, json!({"tool_calls":[command("oldest")]})),
        result(20, json!({"content":"no offset"})),
    ])?;
    let page = fixture.read(Window::Tail(50))?;
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let tools: Vec<_> = rows(&page)
        .into_iter()
        .filter_map(|event| event.get("tool"))
        .map(|tool| {
            let output = &tool["result"]["text"];
            [&tool["title"], &tool["status"], output].map(text)
        })
        .collect();
    assert_eq!(
        tools,
        [
            ["Tool result", "ok", "before any call"],
            ["first", "ok", "one"],
            ["/fixture/a", "error", "invalid path"],
            ["third", "error", "three"],
            ["Tool result", "ok", "extra"],
            ["abandoned", "running", ""],
            ["next", "ok", "done"],
            ["Tool result", "ok", "late"],
            ["open", "running", ""],
            ["answered", "ok", "two"],
            ["Tool result", "ok", "again"],
            ["Tool result", "ok", "outside"],
            ["oldest", "ok", "no offset"],
        ]
    );
    Ok(())
}

#[test]
fn killed_and_stopped_background_commands_are_interrupted() -> Result<()> {
    let kill = json!({"name":"manage_task","args":{"Action":"\"kill\"","TaskId":"\"task-2\""}});
    let finished = "Task id \"synthetic/task-3\" finished";
    let fixture = Fixture::new(&[
        model(
            1,
            json!({"tool_calls":[command("one"),command("two"),command("three")]}),
        ),
        background(2, "synthetic/task-2"),
        background(3, "synthetic/task-3"),
        background(4, "synthetic/task-4"),
        model(5, json!({"tool_calls":[kill]})),
        result(6, json!({"content":"killed"})),
        notice(7, "synthetic/task-3", finished),
    ])?;
    let states = ["interrupted", "ok", "running"].map(|status| ("tool", status));
    let page = fixture.read(Window::Tail(50))?;
    assert_eq!(summary(&page)[..3], states);
    let stopped = "[Notice] All your background tasks have been stopped due to a restart.";
    fixture.append(&[notice(8, "system", stopped)])?;
    let states = ["interrupted", "ok", "interrupted"].map(|status| ("tool", status));
    let page = fixture.read(Window::Tail(50))?;
    assert_eq!(summary(&page)[..3], states);
    Ok(())
}

#[test]
fn task_messages_only_claim_outcomes_they_state() -> Result<()> {
    let endings = [
        ("finished with result:\nDuration: 1s", "ok"),
        ("stopped\nCommand exited with code 0.", "ok"),
        (
            "finished with result:\nCommand exited with code 2.",
            "error",
        ),
        ("failed with result:\nno exit code", "error"),
        ("was canceled", "interrupted"),
        ("timed out", "unconfirmed"),
        (
            "ended\nCommand output:\nmake exited with code 0",
            "unconfirmed",
        ),
    ];
    for (outcome, status) in endings {
        let fixture = Fixture::new(&[
            model(1, json!({"tool_calls":[command("one")]})),
            background(2, "synthetic/task-2"),
            notice(
                3,
                "synthetic/task-2",
                &format!("Task id \"synthetic/task-2\" {outcome}"),
            ),
        ])?;
        let page = fixture.read(Window::Tail(10))?;
        assert_eq!(summary(&page)[0], ("tool", status), "{outcome}");
        assert_eq!(rows(&page)[0]["tool"]["result"]["text"], outcome);
    }
    Ok(())
}

#[test]
fn cancelled_and_interrupted_steps_are_not_failures() -> Result<()> {
    let calls = ["one", "two", "three"].map(command);
    let fixture = Fixture::new(&[
        model(1, json!({"tool_calls":calls})),
        result(
            2,
            json!({"status":"CANCELED","content":"Step was canceled."}),
        ),
        result(
            3,
            json!({"status":"INTERRUPTED","content":"Step was interrupted."}),
        ),
        result(4, json!({"status":"ERROR","error":"invalid path"})),
    ])?;
    let states = ["interrupted", "interrupted", "error"].map(|status| ("tool", status));
    assert_eq!(summary(&fixture.read(Window::Tail(10))?), states);
    Ok(())
}

#[test]
fn a_task_that_ends_outside_the_replay_window_resets_follow_once() -> Result<()> {
    let task = "synthetic/task-2";
    let kill = json!({"name":"manage_task","args":{"Action":"kill","TaskId":"task-2"}});
    let killed = [
        model(8, json!({"tool_calls":[kill]})),
        result(9, json!({"content":"killed"})),
    ];
    let finished = notice(8, task, "Task id \"synthetic/task-2\" finished");
    let stop = "[Notice] All your background tasks have been stopped.";
    let endings = [
        ("ok", vec![finished]),
        ("interrupted", killed.into()),
        ("interrupted", vec![notice(8, "system", stop)]),
    ];
    for (status, ending) in endings {
        let fixture = Fixture::new(&[
            model(1, json!({"tool_calls":[command("one")]})),
            background(2, task),
        ])?;
        let mut page = fixture.read(Window::Tail(20))?;
        let id = rows(&page)[0]["id"].clone();
        let mut follow = |records: &[Value]| -> Result<bool> {
            fixture.append(records)?;
            page = fixture.read(Window::Follow(cursor(&page)?, 20))?;
            Ok(page["reset"] == true)
        };
        for step in 3..6 {
            let reply = "x".repeat(3 * 1024 * 1024);
            assert!(!follow(&[model(step, json!({"content":reply}))])?);
        }
        assert!(follow(&ending)?);
        let call = fixture.read(Window::Full(id.as_str().ok_or(Error::NotFound)?))?;
        assert_eq!(rows(&call)[0]["tool"]["status"], status);
        assert!(!follow(&[model(10, json!({"content":"Next"}))])?);
        let repeat = "Task id \"synthetic/task-2\" was canceled";
        assert!(!follow(&[notice(11, task, repeat)])?);
    }
    Ok(())
}

#[test]
fn pages_walk_back_without_gaps_and_keep_results_with_their_calls() -> Result<()> {
    let filler = "x".repeat(64 * 1024);
    let mut records = vec![user(0, "start")];
    for turn in 0..30 {
        let step = 1 + turn * 2;
        records.push(model(step, json!({"tool_calls":[command("step")]})));
        records.push(result(step + 1, json!({"content":filler,"exit_code":0})));
    }
    let fixture = Fixture::new(&records)?;
    let whole = fixture.read(Window::Tail(100))?;
    assert_eq!(rows(&whole).len(), 31);
    assert!(whole["before"].is_null());
    let mut page = fixture.read(Window::Tail(7))?;
    let mut walked: Vec<Value> = rows(&page).into_iter().cloned().collect();
    while let Some(before) = page["before"].as_str().map(str::to_owned) {
        page = fixture.read(Window::Before(&before, 7))?;
        walked.splice(..0, rows(&page).into_iter().cloned());
    }
    assert_eq!(json!(walked), whole["events"]);
    Ok(())
}

#[test]
fn follow_pairs_appended_results_without_resetting() -> Result<()> {
    let fixture = Fixture::new(&[
        user(0, "first"),
        model(1, json!({"tool_calls":[command("one"),command("two")]})),
        result(2, json!({"content":"one"})),
    ])?;
    let first = fixture.read(Window::Tail(20))?;
    fixture.append(&[result(3, json!({"content":"two"}))])?;
    let second = fixture.read(Window::Follow(cursor(&first)?, 20))?;
    assert_eq!(summary(&second), [("tool", "ok")]);
    assert_eq!(rows(&second)[0]["id"], rows(&first)[2]["id"]);

    fixture.append(&[result(4, json!({"content":"unpaired"}))])?;
    let third = fixture.read(Window::After(cursor(&second)?, 20))?;
    assert!(third.get("reset").is_none());
    assert_eq!(rows(&third)[0]["tool"]["result"]["text"], "unpaired");
    Ok(())
}

#[test]
fn the_complete_file_is_preferred_and_links_are_refused() -> Result<()> {
    let fixture = Fixture::new(&[user(0, "complete")])?;
    let logs = fixture.logs(SESSION);
    let compact = logs.join("transcript.jsonl");
    fs::write(&compact, format!("{}\n", user(0, "compact")))?;
    let database = fixture
        .0
        .join("antigravity-cli/conversations")
        .join(format!("{SESSION}.db"));
    assert_eq!(beside(&database), Some(fixture.file()));
    fs::remove_file(fixture.file())?;
    assert_eq!(beside(&database), Some(compact.clone()));
    let page = fixture.read(Window::Tail(5))?;
    assert_eq!(summary(&page), [("user", "compact")]);
    fs::rename(&compact, fixture.0.join("outside"))?;
    std::os::unix::fs::symlink(fixture.0.join("outside"), &compact)?;
    assert_eq!(path(&fixture.0, SESSION), None);
    assert_eq!(path(&fixture.0, "../outside"), None);
    assert!(
        ReadAdapter::Antigravity
            .retained_transcript(&fixture.0, Path::new("/fixture"), "../outside")
            .is_err()
    );
    Ok(())
}
