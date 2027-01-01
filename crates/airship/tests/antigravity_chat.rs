use super::support::Fixture;
use serde_json::{Value, json};
use std::{
    io::Write,
    os::unix::fs::PermissionsExt,
    path::Path,
    time::{Duration, Instant},
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn append(path: &Path, record: Value) -> TestResult {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    writeln!(file, "{record}")?;
    Ok(())
}

fn started(
    tag: &str,
    runtime: &str,
    prompt: &str,
    script: &dyn Fn(&Path) -> String,
) -> TestResult<Fixture> {
    let fixture = Fixture::start_with(tag, "250", |root| {
        let root = root.canonicalize()?;
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin)?;
        let shim = bin.join(if runtime == "antigravity" {
            "agy"
        } else {
            runtime
        });
        std::fs::write(&shim, format!("#!/bin/sh\n{}\n", script(&root)))?;
        std::fs::set_permissions(shim, std::fs::Permissions::from_mode(0o755))?;
        let path = std::env::var("PATH").unwrap_or_default();
        Ok(vec![
            ("PATH".into(), format!("{}:{path}", bin.display())),
            ("HOME".into(), root.join("work").display().to_string()),
            (
                "GEMINI_HOME".into(),
                root.join("home/units/probe/gemini").display().to_string(),
            ),
        ])
    })?;
    let work = fixture.root.canonicalize()?.join("work");
    let work = work.to_str().ok_or("path")?;
    let arguments = format!("start probe --host local --runtime {runtime} --cwd {work} --prompt");
    let mut arguments: Vec<_> = arguments.split(' ').collect();
    arguments.push(prompt);
    let started = fixture.run(&arguments).ok_or("start")?;
    assert_eq!(started["ok"], true, "{started}");
    Ok(fixture)
}

fn until(
    fixture: &Fixture,
    arguments: &[&str],
    done: &dyn Fn(&Value) -> bool,
) -> TestResult<Value> {
    let begun = Instant::now();
    loop {
        let page = fixture.run(arguments).ok_or("command")?;
        if done(&page["data"]) {
            return Ok(page["data"].clone());
        }
        if begun.elapsed() > crate::support::HANG_GUARD {
            return Err(format!("{arguments:?} did not settle: {page}").into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn observed(fixture: &Fixture) -> TestResult<u32> {
    let database = rusqlite::Connection::open_with_flags(
        fixture.root.join("home/state/control.sqlite3"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    Ok(database.query_row(
        "SELECT count(*) FROM events WHERE kind='runtime.observed'",
        [],
        |row| row.get(0),
    )?)
}

fn settles(fixture: &Fixture, blocked: &Value) -> TestResult {
    let mut saves = observed(fixture)?;
    for window in 0.. {
        std::thread::sleep(Duration::from_secs(2));
        let after = observed(fixture)?;
        if after == saves {
            break;
        }
        assert!(window < 3, "an unchanged dialog is still saved: {after}");
        saves = after;
    }
    let open = fixture.run(&["show", "probe"]).ok_or("show")?;
    assert_eq!(&open["data"]["unit"]["blocked"], blocked, "{open}");
    Ok(())
}

fn open_codex_dialog_is_saved_once(kind: &str) -> TestResult {
    let fixture = started(
        &format!("codex-{kind}"),
        "codex",
        &format!("@dialog {kind}"),
        &|_| {
            format!(
                "exec '{}' _stub-tui --emulate codex \"$@\"",
                env!("CARGO_BIN_EXE_airship")
            )
        },
    )?;
    let row = until(&fixture, &["show", "probe"], &|row| {
        row["unit"]["blocked"]["kind"] == kind && row["unit"]["session_id"].is_string()
    })?;
    settles(&fixture, &row["unit"]["blocked"])
}

#[test]
fn an_open_codex_question_is_saved_once() -> TestResult {
    open_codex_dialog_is_saved_once("question")
}

#[test]
fn an_open_codex_trust_dialog_is_saved_once() -> TestResult {
    open_codex_dialog_is_saved_once("trust")
}

#[test]
#[ignore = "slow service test, run by make check-full"]
fn a_setup_page_on_a_resumed_session_is_saved_once() -> TestResult {
    let screen: Value = serde_json::from_str(include_str!(
        "../../airship-engine/tests/fixtures/runtimes/screens/antigravity/setup--theme.json"
    ))?;
    let screen = screen["screen"].as_str().ok_or("screen")?;
    let fixture = started("agy-resumed", "antigravity", "hello", &|_| {
        format!(
            "case \"$*\" in\n*--conversation*)\nexec 3>>\"$GEMINI_HOME/antigravity-cli/conversations/synthetic-conversation.db\"\nclear\ncat <<'SCREEN'\n{screen}SCREEN\nexec cat ;;\nesac\nexec '{}' _stub-tui --emulate antigravity \"$@\"",
            env!("CARGO_BIN_EXE_airship")
        )
    })?;
    let show = ["show", "probe"];
    until(&fixture, &show, &|row| {
        row["unit"]["session_id"].is_string() && row["unit"]["observation_complete"] == true
    })?;
    let restarted = fixture.run(&["restart", "probe"]).ok_or("restart")?;
    assert_eq!(restarted["ok"], true, "{restarted}");
    let row = until(&fixture, &show, &|row| {
        row["unit"]["blocked"]["kind"] == "setup" && row["unit"]["session_id"].is_string()
    })?;
    assert_eq!(row["unit"]["session_id"], "synthetic-conversation", "{row}");
    settles(&fixture, &row["unit"]["blocked"])
}

#[test]
fn first_run_setup_needs_the_operator_until_it_is_finished() -> TestResult {
    let screen: Value = serde_json::from_str(include_str!(
        "../../airship-engine/tests/fixtures/runtimes/screens/antigravity/setup--theme.json"
    ))?;
    let screen = screen["screen"].as_str().ok_or("screen")?;
    let fixture = started("agy-setup", "antigravity", "hello", &|root| {
        format!(
            "clear\ncat <<'SCREEN'\n{screen}SCREEN\nuntil [ -e '{}' ]; do sleep 0.1; done\nclear\nprintf 'Ready\\n────\\n> \\n────\\n'\nexec cat",
            root.join("finished").display()
        )
    })?;
    let show = ["show", "probe"];
    let row = until(&fixture, &show, &|row| {
        row["unit"]["activity"] == "needs_you"
    })?;
    assert_eq!(row["unit"]["blocked"]["kind"], "setup", "{row}");
    assert_eq!(row["unit"]["reason"], row["unit"]["blocked"]["text"]);
    let refused = fixture.run(&["interrupt", "probe"]).ok_or("interrupt")?;
    assert_eq!(refused["error"]["code"], "dialog_open", "{refused}");
    settles(&fixture, &row["unit"]["blocked"])?;
    std::fs::write(fixture.root.join("finished"), b"")?;
    let ready = until(&fixture, &show, &|row| {
        row["unit"]["blocked"].is_null() && row["unit"]["activity"] != "needs_you"
    })?;
    assert_eq!(ready["unit"]["phase"], "live", "{ready}");
    Ok(())
}

#[test]
fn a_live_antigravity_session_serves_chat_pages() -> TestResult {
    let fixture = started("agy-chat", "antigravity", "hello", &|_| {
        format!(
            "exec '{}' _stub-tui --emulate antigravity \"$@\"",
            env!("CARGO_BIN_EXE_airship")
        )
    })?;
    let root = fixture.root.canonicalize()?;
    let tail = ["transcript", "probe", "--tail", "20"];
    let missing = until(&fixture, &tail, &|page| page["session_id"].is_string())?;
    assert_eq!(missing["reason"], "transcript_missing");
    let session = missing["session_id"].as_str().ok_or("session")?;
    let logs = root
        .join("home/units/probe/gemini/antigravity-cli/brain")
        .join(session)
        .join(".system_generated/logs");
    std::fs::create_dir_all(&logs)?;
    let path = logs.join("transcript_full.jsonl");
    append(
        &path,
        json!({"step_index":0,"type":"USER_INPUT","status":"DONE","created_at":"2026-01-01T00:00:00Z","content":"<USER_REQUEST>\nhello\n</USER_REQUEST>"}),
    )?;
    let page = until(&fixture, &tail, &|page| page["reason"].is_null())?;
    assert_eq!(page["events"][0]["text"], "hello");
    append(
        &path,
        json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-01-01T00:00:01Z","model":"fixture-model","content":"Synthetic reply"}),
    )?;
    let cursor = page["cursor"].as_str().ok_or("cursor")?;
    let delta = until(
        &fixture,
        &["transcript", "probe", "--after", cursor],
        &|page| page["events"][0].is_object(),
    )?;
    assert_ne!(delta["reset"], true);
    assert_eq!(delta["events"][0]["text"], "Synthetic reply");
    Ok(())
}
