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

#[test]
fn a_live_antigravity_session_serves_chat_pages() -> TestResult {
    let fixture = Fixture::start_with("agy-chat", "250", |root| {
        let root = root.canonicalize()?;
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin)?;
        let shim = bin.join("agy");
        std::fs::write(
            &shim,
            format!(
                "#!/bin/sh\nexec '{}' _stub-tui --emulate antigravity \"$@\"\n",
                env!("CARGO_BIN_EXE_airship")
            ),
        )?;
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
    let root = fixture.root.canonicalize()?;
    let work = root.join("work");
    let work = work.to_str().ok_or("path")?;
    let arguments =
        format!("start probe --host local --runtime antigravity --cwd {work} --prompt hello");
    let arguments: Vec<_> = arguments.split(' ').collect();
    let started = fixture.run(&arguments).ok_or("start")?;
    assert_eq!(started["ok"], true, "{started}");
    let until = |arguments: &[&str], done: &dyn Fn(&Value) -> bool| -> TestResult<Value> {
        let begun = Instant::now();
        loop {
            let page = fixture.run(arguments).ok_or("transcript")?;
            if done(&page["data"]) {
                return Ok(page["data"].clone());
            }
            if begun.elapsed() > Duration::from_secs(30) {
                return Err(format!("transcript did not settle: {page}").into());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let tail = ["transcript", "probe", "--tail", "20"];
    let missing = until(&tail, &|page| page["session_id"].is_string())?;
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
    let page = until(&tail, &|page| page["reason"].is_null())?;
    assert_eq!(page["events"][0]["text"], "hello");
    append(
        &path,
        json!({"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-01-01T00:00:01Z","model":"fixture-model","content":"Synthetic reply"}),
    )?;
    let cursor = page["cursor"].as_str().ok_or("cursor")?;
    let delta = until(&["transcript", "probe", "--after", cursor], &|page| {
        page["events"][0].is_object()
    })?;
    assert_ne!(delta["reset"], true);
    assert_eq!(delta["events"][0]["text"], "Synthetic reply");
    Ok(())
}
