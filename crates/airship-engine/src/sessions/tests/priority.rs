use super::*;

fn counted(session: &str, id: &str) -> Value {
    let mut record = message(session, id, 1, "work");
    record["message"]["usage"] = json!({"input_tokens":10,"output_tokens":2,"cache_creation_input_tokens":3,"cache_read_input_tokens":1});
    record
}

fn padding(fixture: &Fixture, path: &std::path::Path, count: usize) -> Result<()> {
    let mut record = json!({"padding":" ".repeat(index::LIMIT / 8)});
    record["sessionId"] = json!(path.file_stem().and_then(|value| value.to_str()));
    for _ in 0..count {
        fixture.append(path, record.clone())?;
    }
    Ok(())
}

fn backlog(history: bool) -> Result<(Fixture, PathBuf)> {
    let fixture = Fixture::new()?;
    fixture
        .database
        .execute_batch(crate::delivery::store::SCHEMA)?;
    fixture.unit("older", "a-old")?;
    let path = fixture.file("a-old", &[counted("a-old", "old-request")])?;
    padding(&fixture, &path, 12)?;
    fixture
        .database
        .execute("UPDATE units SET closed=10,phase='closed'", [])?;
    fixture.unit("current", "z-current")?;
    fixture.unit("duplicate", "z-current")?;
    let current = fixture.file("z-current", &[counted("z-current", "current-request")])?;
    if history {
        fixture.database.execute(
            "UPDATE units SET closed=20,phase='closed' WHERE closed IS NULL",
            [],
        )?;
        fixture.database.execute("INSERT INTO unit_history(id,unit_id,launch_id,name,host,role,runtime,cwd,session_id,started,closed,tags) SELECT 'h-'||id,id,launch_id,name,host,'lane',json_extract(spec,'$.runtime'),json_extract(spec,'$.cwd'),session_id,started,closed,'{}' FROM units", [])?;
    }
    Ok((fixture, current))
}

fn assert_counted(row: &Value) {
    assert_eq!(row["tokens"], 16);
    assert_eq!(row["requests"], 1);
    assert_eq!(row["cold_requests"], 1);
    assert_eq!(
        row["token_kinds"],
        json!({"input":10,"output":2,"cache_write":3,"cache_read":1})
    );
}

#[test]
fn usage_prioritizes_active_sessions_under_backlog() -> Result<()> {
    let (fixture, current) = backlog(false)?;
    let first = usage::run(&fixture.database, &fixture.paths, "local", 1000)?;
    let units = first["hosts"][0]["units"].as_array().ok_or(Error::Closed)?;
    assert_eq!(units[0]["unit"], "older");
    assert!(units[0]["tokens"].is_null());
    for row in &units[1..] {
        assert_counted(row);
    }
    assert_eq!(first["hosts"][0]["tokens"], 16);
    assert_eq!(first["hosts"][0]["tokens_complete"], false);
    let mut progressed = false;
    for _ in 0..5 {
        padding(&fixture, &current, 12)?;
        let next = usage::run(&fixture.database, &fixture.paths, "local", 1000)?;
        assert!(next["hosts"][0]["units"][1]["tokens"].is_null());
        let older = &next["hosts"][0]["units"][0];
        if !older["tokens"].is_null() {
            assert_counted(older);
            progressed = true;
            break;
        }
    }
    assert!(progressed);
    Ok(())
}

#[test]
fn history_prioritizes_newest_returned_sessions_under_backlog() -> Result<()> {
    let (fixture, _) = backlog(true)?;
    let first = usage::history(&fixture.database, &fixture.paths, None, 1000)?;
    let rows = first.as_array().ok_or(Error::Closed)?;
    assert_eq!(rows.len(), 3);
    for row in &rows[..2] {
        assert_counted(&row["record"]);
        assert_eq!(row["record"]["tokens_complete"], true);
        assert_eq!(row["record"]["closed"], 20);
    }
    assert_eq!(rows[2]["record"]["name"], "older");
    assert_eq!(rows[2]["record"]["tokens_complete"], false);
    let mut finished = false;
    for _ in 0..5 {
        let next = usage::history(&fixture.database, &fixture.paths, None, 1000)?;
        if next[2]["record"]["tokens_complete"] == true {
            assert_counted(&next[2]["record"]);
            finished = true;
            break;
        }
    }
    assert!(finished);
    let named = usage::history(&fixture.database, &fixture.paths, Some("h-current"), 1000)?;
    assert_eq!(named.as_array().map(Vec::len), Some(1));
    assert_counted(&named[0]["record"]);
    Ok(())
}

#[test]
fn priority_keeps_progress_when_active_sessions_have_multiple_sources() -> Result<()> {
    let (fixture, current) = backlog(false)?;
    padding(&fixture, &current, 12)?;
    let alternate = fixture.root.join("alternate.jsonl");
    fs::copy(&current, &alternate)?;
    fixture.database.execute(
        "UPDATE units SET closed=20,phase='closed' WHERE id='current'",
        [],
    )?;
    fixture.database.execute(
        "UPDATE retained_sessions SET path=?1 WHERE unit='duplicate'",
        [alternate.to_string_lossy()],
    )?;
    let mut complete = false;
    for _ in 0..6 {
        let next = usage::run(&fixture.database, &fixture.paths, "local", 1000)?;
        if next["hosts"][0]["tokens_complete"] == true {
            assert_eq!(next["hosts"][0]["tokens"], 32);
            let units = next["hosts"][0]["units"].as_array().ok_or(Error::Closed)?;
            for row in units {
                assert_counted(row);
            }
            complete = true;
            break;
        }
    }
    assert!(complete);
    Ok(())
}
