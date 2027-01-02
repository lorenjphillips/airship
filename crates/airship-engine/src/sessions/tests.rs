use super::*;
use crate::{
    operations::random_hex,
    storage::{Error, Result},
};
use serde_json::json;
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::PathBuf,
};

struct Fixture {
    root: PathBuf,
    paths: Paths,
    database: Connection,
}
impl Fixture {
    fn new() -> Result<Self> {
        let root = std::env::temp_dir().join(format!("airship-retained-{}", random_hex(12)?));
        fs::create_dir(&root)?;
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
        let paths = Paths::resolve(&root.join("home"), fs::metadata(&root)?.uid())?;
        let database = crate::storage::open_connection(":memory:", rusqlite::OpenFlags::default())?;
        database.execute_batch(crate::storage::SCHEMA)?;
        database.execute_batch(crate::units::store::SCHEMA)?;
        database.execute_batch(crate::observations::store::SCHEMA)?;
        database.execute_batch(SCHEMA)?;
        database.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,created_at,updated_at,policy_revision) VALUES('generation','operation','request',1,'external:fixture','hash',x'7b7d','start','succeeded','confirmed',1,1,1,0)",[])?;
        Ok(Self {
            root,
            paths,
            database,
        })
    }
    fn unit(&self, id: &str, session: &str) -> Result<()> {
        self.unit_runtime(id, session, "claude")
    }
    fn unit_runtime(&self, id: &str, session: &str, runtime: &str) -> Result<()> {
        let spec = json!({"runtime":runtime,"cwd":self.root,"launch":{"env":{"HOME":self.root}}});
        self.database.execute("INSERT INTO units VALUES(?1,?1,'local',?2,?3,?4,'%1','live',NULL,1,1,NULL,'operation')",params![id,spec.to_string(),format!("launch-{id}"),session])?;
        self.database.execute("INSERT INTO unit_launches(id,operation_id,unit_id,phase,created_at) VALUES(?1,'operation',?2,'released',1)",params![format!("launch-{id}"),id])?;
        Ok(())
    }
    fn file(&self, session: &str, records: &[Value]) -> Result<PathBuf> {
        let path = self.root.join(format!("{session}.jsonl"));
        let mut file = fs::File::create(&path)?;
        for record in records {
            serde_json::to_writer(&mut file, record)?;
            file.write_all(b"\n")?;
        }
        self.database.execute(
            "UPDATE retained_sessions SET path=?1 WHERE session=?2",
            params![path.to_string_lossy(), session],
        )?;
        Ok(path)
    }
    fn append(&self, path: &std::path::Path, record: Value) -> Result<()> {
        let mut file = OpenOptions::new().append(true).open(path)?;
        serde_json::to_writer(&mut file, &record)?;
        file.write_all(b"\n")?;
        Ok(())
    }
    fn search(&self, query: &str, limit: usize, before: &str) -> Result<Value> {
        let mut before = before.to_owned();
        for _ in 0..32 {
            let value = search::run(
                &self.database,
                &self.paths,
                Search {
                    host: "local".into(),
                    query: query.into(),
                    unit: String::new(),
                    limit,
                    before,
                },
                1000,
            )?;
            if value["complete"] == true {
                return Ok(value);
            }
            before = value["before"].as_str().ok_or(Error::Closed)?.to_owned();
        }
        Err(Error::StoreBusy)
    }
    fn transcript(
        &self,
        session: &str,
        tail: usize,
        before: &str,
        full: &str,
        around: &str,
    ) -> Result<Value> {
        search::transcript(
            &self.database,
            &self.paths,
            Transcript {
                host: "local".into(),
                unit: "unit".into(),
                session: session.into(),
                tail,
                before: before.into(),
                full: full.into(),
                around: around.into(),
            },
            1000,
        )
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn message(session: &str, id: &str, at: u64, body: &str) -> Value {
    json!({"type":"assistant","sessionId":session,"uuid":id,"timestamp":at,"message":{"id":id,"content":[{"type":"text","text":body}]}})
}
fn token<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    value[field].as_str().ok_or(Error::Closed)
}

#[test]
fn clear_retains_both_sessions_and_closed_units_still_have_transcripts() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.unit("unit", "old")?;
    fixture.file(
        "old",
        &[message("old", "old-event", 1, "retained old message")],
    )?;
    fixture.database.execute(
        "UPDATE units SET session_id='new',closed=10,phase='closed' WHERE id='unit'",
        [],
    )?;
    fixture.file(
        "new",
        &[message("new", "new-event", 2, "retained new message")],
    )?;
    let results = fixture.search("retained", 30, "")?;
    assert_eq!(results["results"].as_array().map(Vec::len), Some(2));
    let old = fixture.transcript("old", 20, "", "", "")?;
    assert_eq!(old["events"][0]["text"], "retained old message");
    assert_eq!(old["session_id"], "old");
    Ok(())
}

#[test]
fn cursor_pins_event_versions_and_ownership_across_append_and_rename() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.unit("unit", "session")?;
    let path = fixture.file(
        "session",
        &(1..=3)
            .map(|at| message("session", &format!("event-{at}"), at, "needle"))
            .collect::<Vec<_>>(),
    )?;
    let first = fixture.search("needle", 1, "")?;
    assert_eq!(first["results"][0]["ts"], 3.0);
    fixture.append(&path, message("session", "new", 100, "needle"))?;
    fixture
        .database
        .execute("UPDATE units SET name='renamed' WHERE id='unit'", [])?;
    let latest = fixture.search("needle", 1, "")?;
    assert_eq!(latest["results"][0]["ts"], 100.0);
    let second = fixture.search("needle", 1, token(&first, "before")?)?;
    assert_eq!(second["results"][0]["ts"], 2.0);
    assert_eq!(second["results"][0]["unit"], "unit");
    assert!(
        fixture
            .search("different", 1, token(&first, "before")?)
            .is_err()
    );
    Ok(())
}

#[test]
fn a_transcript_that_grows_before_it_is_indexed_is_read_in_the_same_pass() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.unit("unit", "session")?;
    let path = fixture.file("session", &[message("session", "first", 1, "before")])?;
    let mut index = index::open(&fixture.paths, 1000)?;
    let references = index::references(&fixture.database, "unit")?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut warnings = Vec::new();
    let authority = &fixture.database;
    index::prepare(
        authority,
        &mut index,
        &references,
        &mut warnings,
        deadline,
        0,
    )?;
    fixture.append(&path, message("session", "second", 2, "after"))?;
    assert!(index::ingest(
        authority,
        &mut index,
        &references,
        &mut warnings,
        deadline
    )?);
    assert!(warnings.is_empty(), "{warnings:?}");
    let ids = "SELECT group_concat(json_extract(payload,'$.text')) FROM versions";
    let indexed: String = index.query_row(ids, [], |row| row.get(0))?;
    assert_eq!(indexed, "before");
    drop(index);
    let page = fixture.transcript("session", 100, "", "", "")?;
    assert_eq!(page["events"].as_array().map(Vec::len), Some(2));
    Ok(())
}

#[test]
fn unicode_folds_map_expansions_to_original_scalar_ranges() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.unit("unit", "session")?;
    fixture.file(
        "session",
        &[message("session", "event", 1, "A Straße Σς ﬃ end")],
    )?;
    let found = fixture.search("STRASSE", 30, "")?;
    assert_eq!(found["results"][0]["ranges"], json!([[2, 8]]));
    assert_eq!(
        fixture.search("σσ", 30, "")?["results"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    assert_eq!(
        fixture.search("ffi", 30, "")?["results"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    assert!(fixture.search(" ", 30, "").is_err());
    assert!(fixture.search(&"x".repeat(257), 30, "").is_err());
    Ok(())
}

#[test]
fn same_record_blocks_page_individually_and_full_lifts_text_cap() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.unit("unit", "session")?;
    let mut record = message("session", "event", 1, "first");
    record["message"]["content"] = json!([{"type":"text","text":"first"},{"type":"thinking","thinking":"middle"},{"type":"text","text":"x".repeat(20000)}]);
    fixture.file("session", &[record])?;
    let last = fixture.transcript("session", 1, "", "", "")?;
    assert_eq!(
        last["events"][0]["text"].as_str().map(str::len),
        Some(16384)
    );
    let full = fixture.transcript("session", 1, "", token(&last["events"][0], "id")?, "")?;
    assert_eq!(
        full["events"][0]["text"].as_str().map(str::len),
        Some(20000)
    );
    let middle = fixture.transcript("session", 1, token(&last, "before")?, "", "")?;
    assert_eq!(middle["events"][0]["text"], "middle");
    let first = fixture.transcript("session", 1, token(&middle, "before")?, "", "")?;
    assert_eq!(first["events"][0]["text"], "first");
    assert!(first["before"].is_null());
    let around = fixture.transcript("session", 100, "", "", token(&middle["events"][0], "id")?)?;
    assert_eq!(around["events"].as_array().map(Vec::len), Some(3));
    Ok(())
}

#[test]
fn usage_counts_streaming_message_maxima_and_unique_sessions() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.unit("unit", "session")?;
    fixture.unit("second", "session")?;
    let mut first = message("session", "message", 1, "text");
    first["requestId"] = json!("request");
    first["message"]["usage"] = json!({"input_tokens":10,"output_tokens":2,"cache_read_input_tokens":4,"cache_creation_input_tokens":3});
    let mut update = first.clone();
    update["message"]["usage"]["output_tokens"] = json!(5);
    fixture.file("session", &[first, update])?;
    let usage = usage::run(&fixture.database, &fixture.paths, "local", 1000)?;
    assert_eq!(usage["hosts"][0]["tokens"], 22);
    assert_eq!(usage["hosts"][0]["tokens_complete"], true);
    assert_eq!(usage["hosts"][0]["units"].as_array().map(Vec::len), Some(2));
    Ok(())
}

#[test]
fn finished_history_reads_current_session_usage_and_missing_transcripts_are_unknown() -> Result<()>
{
    let mut fixture = Fixture::new()?;
    fixture
        .database
        .execute_batch(crate::delivery::store::SCHEMA)?;
    fixture.unit("finished", "session")?;
    fixture.unit("missing", "unavailable")?;
    let mut record = message("session", "request", 1, "finished work");
    record["message"]["usage"] = json!({"input_tokens":10,"cache_creation_input_tokens":8,"cache_read_input_tokens":3,"output_tokens":2});
    let path = fixture.file("session", &[record])?;
    fixture
        .database
        .execute("UPDATE units SET closed=10,phase='closed'", [])?;
    fixture.database.execute("INSERT INTO unit_history(id,unit_id,launch_id,name,host,role,runtime,cwd,session_id,started,closed,tags) SELECT 'h-'||id,id,launch_id,name,host,'lane',json_extract(spec,'$.runtime'),json_extract(spec,'$.cwd'),session_id,started,closed,'{}' FROM units", [])?;
    let read = |fixture: &mut Fixture, key: Option<&str>| {
        apply(
            &mut fixture.database,
            &fixture.paths,
            Request::HistoryUsage {
                key: key.map(String::from),
            },
            1000,
        )
    };
    fixture.database.execute_batch(
        "WITH RECURSIVE ids(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM ids WHERE i<10001)
         INSERT INTO units SELECT 'past-'||i,'past',host,spec,'l-'||i,'s-'||i,NULL,'closed',NULL,
         1,1,2,operation_id FROM ids CROSS JOIN units WHERE id='finished';",
    )?;
    seed(&fixture.database)?;
    let history = read(&mut fixture, None)?;
    let rows = history.as_array().ok_or(Error::Closed)?;
    assert_eq!(rows.len(), 2);
    let finished = &rows
        .iter()
        .find(|row| row["record"]["name"] == "finished")
        .ok_or(Error::Closed)?["record"];
    assert_eq!(finished["tokens"], 23);
    assert_eq!(finished["tokens_complete"], true);
    assert_eq!(
        finished["token_kinds"],
        json!({"input":10,"cache_write":8,"cache_read":3,"output":2})
    );
    assert_eq!(finished["requests"], 1);
    assert_eq!(finished["cold_requests"], 1);
    let missing = &rows
        .iter()
        .find(|row| row["record"]["name"] == "missing")
        .ok_or(Error::Closed)?["record"];
    assert_eq!(missing["tokens_complete"], false);
    for field in ["tokens", "token_kinds", "requests", "cold_requests"] {
        assert_eq!(missing.get(field), Some(&Value::Null));
    }
    let mut later = message("session", "later", 2, "more work");
    later["message"]["usage"] = json!({"input_tokens":1,"output_tokens":1});
    fixture.append(&path, later)?;
    fixture.database.progress_handler(30000, Some(|| true))?;
    seed(&fixture.database)?;
    let shown = read(&mut fixture, Some("h-finished"))?;
    fixture.database.progress_handler(0, None::<fn() -> bool>)?;
    assert_eq!(shown.as_array().map(Vec::len), Some(1));
    assert_eq!(shown[0]["record"]["tokens"], 25);
    assert_eq!(shown[0]["record"]["requests"], 2);
    fs::rename(&path, fixture.root.join("unreadable.jsonl"))?;
    let missing = read(&mut fixture, Some("h-finished"))?;
    assert_eq!(missing[0]["record"]["tokens"], Value::Null);
    assert_eq!(missing[0]["record"]["tokens_complete"], false);
    fs::rename(fixture.root.join("unreadable.jsonl"), &path)?;
    assert_eq!(
        read(&mut fixture, Some("h-finished"))?[0]["record"]["tokens"],
        25
    );
    let (sources, events, totals) = retention::index_counts(&fixture)?;
    assert!(sources > 0 && events > 0 && totals > 0);
    fixture.unit("shared", "session")?;
    fixture.database.execute("DELETE FROM unit_history", [])?;
    assert_eq!(read(&mut fixture, None)?, json!([]));
    assert_eq!(
        retention::index_counts(&fixture)?,
        (sources, events, totals)
    );
    fixture.database.execute(
        "UPDATE retained_sessions SET session='new' WHERE unit='shared'",
        [],
    )?;
    assert_eq!(read(&mut fixture, None)?, json!([]));
    assert_eq!(retention::index_counts(&fixture)?, (0, 0, 0));
    Ok(())
}

#[test]
fn usage_splits_tokens_by_kind_and_counts_cold_requests() -> Result<()> {
    let fixture = Fixture::new()?;
    let codex = "11111111-2222-4333-8444-555555555555";
    fixture.unit("unit", "session")?;
    fixture.unit("shared", "session")?;
    fixture.unit_runtime("other", codex, "codex")?;
    let request = |id: &str, usage: Value| {
        let mut record = message("session", id, 1, "text");
        record["message"]["usage"] = usage;
        record
    };
    let cold = json!({"input_tokens":10,"cache_creation_input_tokens":100,"cache_read_input_tokens":20,"output_tokens":1,
        "cache_creation":{"ephemeral_5m_input_tokens":30,"ephemeral_1h_input_tokens":70}});
    let mut settled = cold.clone();
    settled["output_tokens"] = json!(9);
    settled["output_tokens_details"] = json!({"thinking_tokens":4});
    let path = fixture.file("session", &[
        request("cold", cold),
        request("cold", settled),
        request("warm", json!({"input_tokens":1,"cache_creation_input_tokens":5,"cache_read_input_tokens":120,"output_tokens":2,
            "cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":5}})),
        request("local", json!({"input_tokens":0,"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"output_tokens":0})),
    ])?;
    let count = |at: u64, total: Value, last: Value| json!({"type":"event_msg","timestamp":at,"payload":{"type":"token_count","info":{"total_token_usage":total,"last_token_usage":last}}});
    let first = json!({"input_tokens":100,"cached_input_tokens":10,"cache_write_input_tokens":60,"output_tokens":5,"reasoning_output_tokens":2});
    let last = json!({"input_tokens":110,"cached_input_tokens":90,"cache_write_input_tokens":0,"output_tokens":5});
    let sum = json!({"input_tokens":210,"cached_input_tokens":100,"cache_write_input_tokens":60,"output_tokens":10,"reasoning_output_tokens":3});
    let rollout = fixture.file(
        codex,
        &[
            json!({"type":"session_meta","timestamp":1,"payload":{"id":codex,"cwd":fixture.root}}),
            count(1, first.clone(), first),
            count(2, sum.clone(), last.clone()),
            count(3, sum, last),
        ],
    )?;
    let usage = usage::run(&fixture.database, &fixture.paths, "local", 1000)?;
    let host = &usage["hosts"][0];
    let unit = |name: &str| {
        let rows = host["units"].as_array().into_iter().flatten();
        rows.into_iter().find(|row| row["unit"] == name).cloned()
    };
    let claude = unit("unit").ok_or(Error::Closed)?;
    assert_eq!(claude["tokens"], 267);
    assert_eq!(
        claude["token_kinds"],
        json!({"input":11,"cache_write":105,"cache_write_5m":30,"cache_write_1h":75,"cache_read":140,"output":11,"reasoning":4})
    );
    assert_eq!(claude["requests"], 2);
    assert_eq!(claude["cold_requests"], 1);
    let other = unit("other").ok_or(Error::Closed)?;
    assert_eq!(other["tokens"], 220);
    assert_eq!(
        other["token_kinds"],
        json!({"input":50,"cache_write":60,"cache_read":100,"output":10,"reasoning":3})
    );
    assert_eq!(other["requests"], 2);
    assert_eq!(other["cold_requests"], 1);
    assert_eq!(other["observed_at"], 3.0);
    assert_eq!(host["tokens"], 487);
    assert_eq!(
        host["token_kinds"],
        json!({"input":61,"cache_write":165,"cache_write_5m":30,"cache_write_1h":75,"cache_read":240,"output":21,"reasoning":7})
    );
    assert_eq!(host["requests"], 4);
    assert_eq!(host["cold_requests"], 2);

    fixture.append(
        &path,
        request("later", json!({"input_tokens":1,"output_tokens":1})),
    )?;
    fixture.append(
        &rollout,
        count(
            4,
            json!({"input_tokens":310,"output_tokens":10}),
            json!({"input_tokens":100,"output_tokens":0}),
        ),
    )?;
    let usage = usage::run(&fixture.database, &fixture.paths, "local", 1000)?;
    let host = &usage["hosts"][0];
    assert_eq!(host["requests"], 6);
    let rows = host["units"].as_array().into_iter().flatten();
    let other = rows.into_iter().find(|row| row["unit"] == "other");
    let other = other.ok_or(Error::Closed)?;
    assert_eq!(other["token_kinds"], json!({"input":310,"output":10}));
    assert!(other.get("cold_requests").is_none());
    Ok(())
}

#[test]
fn malformed_and_compressed_sources_report_string_warnings() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.unit("unit", "session")?;
    let path = fixture.file("session", &[message("session", "event", 1, "needle")])?;
    OpenOptions::new()
        .append(true)
        .open(&path)?
        .write_all(b"invalid json\n")?;
    let found = fixture.search("needle", 30, "")?;
    assert!(
        found["warnings"]
            .as_array()
            .is_some_and(|warnings| warnings.iter().all(Value::is_string) && !warnings.is_empty())
    );
    let compressed = fixture.root.join("session.jsonl.zst");
    fs::write(&compressed, b"synthetic compressed placeholder")?;
    fixture.database.execute(
        "UPDATE retained_sessions SET path=?1",
        [compressed.to_string_lossy().as_ref()],
    )?;
    let found = fixture.search("needle", 30, "")?;
    assert_eq!(found["results"], json!([]));
    assert!(
        found["warnings"]
            .to_string()
            .contains("compressed_transcript")
    );
    Ok(())
}

#[test]
fn missing_totals_and_empty_hosts_stay_unknown() -> Result<()> {
    let fixture = Fixture::new()?;
    let empty = usage::run(&fixture.database, &fixture.paths, "local", 1000)?;
    assert!(empty["hosts"][0]["tokens"].is_null());
    assert_eq!(empty["hosts"][0]["tokens_complete"], false);
    fixture.unit("unit", "missing")?;
    let missing = usage::run(&fixture.database, &fixture.paths, "local", 1000)?;
    assert!(missing["hosts"][0]["tokens"].is_null());
    assert_eq!(missing["hosts"][0]["tokens_complete"], false);
    Ok(())
}

#[test]
fn index_rebuild_rejects_old_cursors_and_files_are_private() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.unit("unit", "session")?;
    fixture.file(
        "session",
        &[
            message("session", "one", 1, "needle"),
            message("session", "two", 2, "needle"),
        ],
    )?;
    let first = fixture.search("needle", 1, "")?;
    assert_eq!(
        fs::metadata(fixture.paths.session_index())?.mode() & 0o777,
        0o600
    );
    fs::remove_file(fixture.paths.session_index())?;
    assert!(
        fixture
            .search("needle", 1, token(&first, "before")?)
            .is_err()
    );
    assert_eq!(
        fixture.search("needle", 30, "")?["results"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    Ok(())
}

#[test]
fn forget_prunes_ownership_and_invalidates_cached_cursors() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.unit("unit", "session")?;
    fixture.file(
        "session",
        &[
            message("session", "one", 1, "needle"),
            message("session", "two", 2, "needle"),
        ],
    )?;
    fixture
        .database
        .execute("UPDATE units SET closed=10 WHERE id='unit'", [])?;
    fixture.database.execute("INSERT INTO unit_history VALUES('history','unit','launch-unit','unit','local','agent','claude','/fixture','session',1,10,NULL,'{}')",[])?;
    let first = fixture.search("needle", 1, "")?;
    fixture
        .database
        .execute("DELETE FROM unit_history WHERE id='history'", [])?;
    assert!(
        fixture
            .search("needle", 1, token(&first, "before")?)
            .is_err()
    );
    seed(&fixture.database)?;
    assert_eq!(
        fixture
            .database
            .query_row("SELECT count(*) FROM retained_sessions", [], |row| {
                crate::storage::unsigned(row, 0)
            })?,
        0
    );
    Ok(())
}

#[test]
fn large_index_passes_resume_after_reopening_the_derived_store() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.unit("unit", "session")?;
    let body = format!("{} needle", "x".repeat(1024 * 1024));
    fixture.file(
        "session",
        &(0..10)
            .map(|index| message("session", &format!("large-{index}"), index, &body))
            .collect::<Vec<_>>(),
    )?;
    let first = search::run(
        &fixture.database,
        &fixture.paths,
        Search {
            host: "local".into(),
            query: "needle".into(),
            unit: String::new(),
            limit: 30,
            before: String::new(),
        },
        1000,
    )?;
    assert_eq!(first["complete"], false);
    assert_eq!(first["results"], json!([]));
    let complete = fixture.search("needle", 30, token(&first, "before")?)?;
    assert_eq!(complete["results"].as_array().map(Vec::len), Some(10));
    assert!(
        complete["results"]
            .as_array()
            .is_some_and(|rows| rows.iter().all(|row| row["ranges"] == json!([[80, 86]])))
    );
    assert!(
        complete["results"]
            .as_array()
            .is_some_and(|rows| rows.iter().all(|row| row["snippet"]
                .as_str()
                .is_some_and(|snippet| snippet.chars().count() <= 336)))
    );
    Ok(())
}

#[test]
fn tool_results_update_one_logical_event_and_search_the_full_output() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.unit("unit", "session")?;
    let mut call = message("session", "call", 1, "");
    call["message"]["content"] = json!([{"type":"tool_use","id":"tool","name":"Read","input":{"file_path":"/fixture/document"}}]);
    fixture.file("session",&[call,json!({"type":"user","sessionId":"session","uuid":"result","timestamp":2,"message":{"content":[{"type":"tool_result","tool_use_id":"tool","content":"needle in tool output"}]}})])?;
    let found = fixture.search("needle", 30, "")?;
    assert_eq!(found["results"].as_array().map(Vec::len), Some(1));
    let full = fixture.transcript(
        "session",
        20,
        "",
        token(&found["results"][0], "event_id")?,
        "",
    )?;
    assert_eq!(full["events"][0]["kind"], "tool");
    assert_eq!(
        full["events"][0]["tool"]["result"]["text"],
        "needle in tool output"
    );
    Ok(())
}

#[test]
fn archived_exact_sessions_supply_usage_snapshots_without_quota_summing() -> Result<()> {
    let fixture = Fixture::new()?;
    let session = "11111111-2222-4333-8444-555555555555";
    fixture.unit_runtime("unit", session, "codex")?;
    let directory = fixture.root.join(".codex/archived_sessions");
    fs::create_dir_all(&directory)?;
    let path = directory.join(format!("rollout-fixture-{session}.jsonl"));
    let records = [
        json!({"type":"session_meta","timestamp":1000,"payload":{"id":session,"cwd":fixture.root,"creator_account_id":"fixture-account"}}),
        json!({"type":"event_msg","timestamp":1000,"payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"output_tokens":5}},"rate_limits":{"limit_id":"fixture-bucket","plan_type":"fixture-plan","primary":{"used_percent":70,"window_minutes":300,"resets_at":1100}}}}),
        json!({"type":"response_item","timestamp":1000,"payload":{"type":"message","id":"message","role":"assistant","content":[{"type":"output_text","text":"archived needle"}]}}),
    ];
    let mut file = fs::File::create(path)?;
    for record in records {
        serde_json::to_writer(&mut file, &record)?;
        file.write_all(b"\n")?;
    }
    let found = fixture.search("needle", 30, "")?;
    assert_eq!(found["results"].as_array().map(Vec::len), Some(1));
    let usage = usage::run(&fixture.database, &fixture.paths, "local", 1000)?;
    assert_eq!(usage["hosts"][0]["tokens"], 105);
    assert_eq!(
        usage["hosts"][0]["accounts"][0]["account"],
        "fixture-account"
    );
    assert_eq!(
        usage["hosts"][0]["accounts"][0]["windows"][0]["used_percent"],
        70.0
    );
    Ok(())
}

#[test]
fn a_transcript_for_another_session_never_establishes_ownership() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.unit("unit", "owned")?;
    fixture.file("owned", &[message("unowned", "event", 1, "private needle")])?;
    let found = fixture.search("needle", 30, "")?;
    assert_eq!(found["results"], json!([]));
    assert!(
        found["warnings"]
            .to_string()
            .contains("session_header_mismatch")
    );
    assert!(fixture.transcript("unowned", 20, "", "", "").is_err());
    Ok(())
}

#[test]
fn sanitized_quota_windows_survive_a_replaced_unit_launch() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.unit("unit", "session")?;
    fixture.file("session", &[message("session", "event", 1, "text")])?;
    observe(
        &fixture.database,
        &crate::observations::Projection {
            fence: crate::observations::Fence {
                unit: "unit".into(),
                launch: "launch-unit".into(),
                session: Some("session".into()),
                unit_revision: 1,
                revision: 0,
            },
            runtime: "claude".into(),
            data: json!({"usage":{"plan":null,"observed_at":1000,"windows":[{"id":"five_hour","used_percent":42,"window_minutes":300,"resets_at":1100,"observed_at":1000}]}}),
        },
        1000,
    )?;
    fixture.database.execute(
        "UPDATE units SET launch_id='replacement' WHERE id='unit'",
        [],
    )?;
    let usage = usage::run(&fixture.database, &fixture.paths, "local", 1200)?;
    assert_eq!(
        usage["hosts"][0]["accounts"][0]["windows"][0]["reported_used_percent"],
        42
    );
    assert_eq!(
        usage["hosts"][0]["accounts"][0]["windows"][0]["state"],
        "reset_passed"
    );
    Ok(())
}

#[test]
fn a_partial_statusline_preserves_each_older_window_timestamp() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.unit("unit", "session")?;
    let mut projection = crate::observations::Projection {
        fence: crate::observations::Fence {
            unit: "unit".into(),
            launch: "launch-unit".into(),
            session: Some("session".into()),
            unit_revision: 1,
            revision: 0,
        },
        runtime: "claude".into(),
        data: json!({"usage":{"plan":null,"observed_at":1000,"windows":[{"id":"five_hour","used_percent":42,"window_minutes":300,"resets_at":1100,"observed_at":1000}]}}),
    };
    observe(&fixture.database, &projection, 1000)?;
    projection.data = json!({"usage":{"plan":null,"observed_at":1200,"windows":[{"id":"seven_day","used_percent":15,"window_minutes":10080,"resets_at":2000,"observed_at":1200}]}});
    observe(&fixture.database, &projection, 1200)?;
    let usage = usage::run(&fixture.database, &fixture.paths, "local", 1200)?;
    let windows = &usage["hosts"][0]["accounts"][0]["windows"];
    assert_eq!(windows.as_array().map(Vec::len), Some(2));
    assert_eq!(windows[0]["observed_at"], 1000.0);
    assert_eq!(windows[0]["state"], "reset_passed");
    assert_eq!(windows[1]["state"], "fresh");
    let retained = usage::accounts(&fixture.database)?;
    assert_eq!(
        retained["claude:default"][0]["windows"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    Ok(())
}

#[test]
fn a_reading_stays_with_the_account_that_reported_it() -> Result<()> {
    let mut fixture = Fixture::new()?;
    fixture.unit("unit", "session")?;
    let mut projection = crate::observations::Projection {
        fence: crate::observations::Fence {
            unit: "unit".into(),
            launch: "launch-unit".into(),
            session: Some("session".into()),
            unit_revision: 1,
            revision: 0,
        },
        runtime: "claude".into(),
        data: json!({"usage":{"plan":null,"observed_at":1000,"windows":[{"id":"five_hour","used_percent":100,"window_minutes":300,"resets_at":5000,"observed_at":1000}]}}),
    };
    observe(&fixture.database, &projection, 1000)?;
    fixture.database.execute("UPDATE units SET launch_id='switched',spec=json_set(spec,'$.launch.env.AIRSHIP_ACCOUNT','claude:spare') WHERE id='unit'", [])?;
    let retained = usage::accounts(&fixture.database)?;
    assert_eq!(
        retained["claude:default"][0]["windows"][0]["used_percent"],
        100
    );
    assert!(retained["claude:spare"].is_null(), "{retained}");
    projection.fence.launch = "switched".into();
    projection.data = json!({"usage":{"plan":null,"observed_at":1200,"windows":[{"id":"seven_day","used_percent":15,"window_minutes":10080,"resets_at":9000,"observed_at":1200}]}});
    observe(&fixture.database, &projection, 1200)?;
    let retained = usage::accounts(&fixture.database)?;
    let ids = |account: &str| -> Vec<Value> {
        retained[account][0]["windows"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|window| window["id"].clone())
            .collect()
    };
    assert_eq!(ids("claude:default"), [json!("five_hour")]);
    assert_eq!(ids("claude:spare"), [json!("seven_day")]);
    fixture.database.pragma_update(None, "query_only", true)?;
    let read = apply(
        &mut fixture.database,
        &fixture.paths,
        Request::AccountUsage,
        1200,
    )?;
    assert_eq!(read, retained, "account reads must not write");
    fixture.database.pragma_update(None, "query_only", false)?;
    fixture
        .database
        .execute("DELETE FROM retained_sessions WHERE unit='unit'", [])?;
    assert_eq!(usage::accounts(&fixture.database)?, json!({}));
    Ok(())
}

mod attachments;
mod growth;
mod priority;
mod retention;

#[test]
fn retained_search_pairs_messages_across_index_passes() -> Result<()> {
    let fixture = Fixture::new()?;
    let session = "11111111-2222-4333-8444-555555555555";
    fixture.unit_runtime("unit", session, "codex")?;
    let path = fixture.file(session, &[
        json!({"type":"session_meta","payload":{"id":session}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user","turn_id":"one","content":"needle question"}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","turn_id":"one","content":"needle reply"}}),
    ])?;
    let mut file = OpenOptions::new().append(true).open(&path)?;
    let padding = " ".repeat(index::LIMIT / 3);
    for _ in 0..3 {
        writeln!(file, "{{}}{padding}")?;
    }
    fixture.append(&path, json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"one","item":{"type":"UserMessage","content":"needle question"}}}))?;
    fixture.append(&path, json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"one","last_agent_message":"needle reply"}}))?;
    let results = fixture.search("needle", 10, "")?;
    assert_eq!(results["results"].as_array().map(Vec::len), Some(2));
    Ok(())
}

#[test]
fn retained_commands_replace_scripts_across_index_passes() -> Result<()> {
    for output_first in [false, true] {
        let fixture = Fixture::new()?;
        let session = "11111111-2222-4333-8444-555555555555";
        fixture.unit_runtime("unit", session, "codex")?;
        let path = fixture.file(session, &[
            json!({"type":"session_meta","payload":{"id":session}}),
            json!({"type":"response_item","payload":{"type":"custom_tool_call","name":"exec","call_id":"script","input":"text(await tools.exec_command({cmd:'echo needle'}))"}}),
        ])?;
        let output = json!({"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"script","output":"needle"}});
        if output_first {
            fixture.append(&path, output.clone())?;
        }
        let mut file = OpenOptions::new().append(true).open(&path)?;
        let padding = " ".repeat(index::LIMIT / 3);
        for _ in 0..3 {
            writeln!(file, "{{}}{padding}")?;
        }
        fixture.append(&path, json!({"type":"event_msg","payload":{"type":"item_completed","item":{"type":"CommandExecution","id":"child","command":["echo","needle"],"status":"completed","exit_code":0,"stdout":"needle"}}}))?;
        if !output_first {
            fixture.append(&path, output)?;
        }
        fixture.search("needle", 10, "")?;
        let rows = fixture.transcript(session, 10, "", "", "")?;
        assert_eq!(rows["events"].as_array().map(Vec::len), Some(2));
        assert_eq!(rows["events"][1]["tool"]["call_id"], "child");
    }
    Ok(())
}

#[test]
fn antigravity_sessions_are_indexed_and_pair_results_across_passes() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.unit_runtime("unit", "agy-session", "antigravity")?;
    let logs = fixture
        .root
        .join(".gemini/antigravity-cli/brain/agy-session/.system_generated/logs");
    fs::create_dir_all(&logs)?;
    let path = logs.join("transcript.jsonl");
    fs::File::create(&path)?;
    let call = json!({"name":"run_command","args":{"CommandLine":"\"synthetic\""}});
    let records = [
        json!({"step_index":0,"type":"USER_INPUT","content":"<USER_REQUEST>needle</USER_REQUEST>"}),
        json!({"step_index":1,"type":"PLANNER_RESPONSE","tool_calls":[call,call]}),
        json!({"step_index":3,"type":"GENERIC","content":"second","exit_code":1}),
        json!({"step_index":2,"type":"GENERIC","content":"first"}),
        json!({"step_index":4,"type":"GENERIC","content":"unpaired"}),
    ];
    let mut page = Value::Null;
    for record in records {
        fixture.append(&path, record)?;
        page = fixture.transcript("agy-session", 20, "", "", "")?;
    }
    let results: Vec<_> = page["events"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|event| event["tool"]["result"]["text"].as_str())
        .collect();
    assert_eq!(
        results,
        [None, Some("first"), Some("second"), Some("unpaired")]
    );
    assert_eq!(page["events"][2]["tool"]["status"], "error");
    let found = fixture.search("needle", 10, "")?;
    assert_eq!(found["results"].as_array().map(Vec::len), Some(1));
    Ok(())
}

#[test]
fn antigravity_first_row_drops_only_the_preamble_that_launch_sent() -> Result<()> {
    let brief = "You are unit on fixture.";
    let sent = format!("{brief}\n\nFix the parser");
    let cases = [
        (
            Some("Fix the parser"),
            sent.as_str(),
            vec!["Fix the parser", &sent],
        ),
        (None, brief, vec![&sent]),
        (Some("Another task"), &sent, vec![&sent, &sent]),
    ];
    for (prompt, recorded, shown) in cases {
        let fixture = Fixture::new()?;
        fixture.unit_runtime("unit", "agy-session", "antigravity")?;
        fixture.database.execute(
            "INSERT INTO unit_launch_specs VALUES('launch-unit',?1)",
            [json!({"launch":{"brief":brief,"prompt":prompt}}).to_string()],
        )?;
        let logs = fixture
            .root
            .join(".gemini/antigravity-cli/brain/agy-session/.system_generated/logs");
        fs::create_dir_all(&logs)?;
        let path = logs.join("transcript.jsonl");
        fs::File::create(&path)?;
        for (step, text) in [(0, recorded), (4, sent.as_str())] {
            let content = format!(
                "<USER_REQUEST>\n{text}\n</USER_REQUEST>\n<USER_SETTINGS_CHANGE>\nsynthetic\n</USER_SETTINGS_CHANGE>"
            );
            fixture.append(
                &path,
                json!({"step_index":step,"type":"USER_INPUT","content":content}),
            )?;
        }
        let texts = |events: &[Value]| -> Vec<String> {
            let text = |event: &Value| event["text"].as_str().map(str::to_owned);
            events.iter().filter_map(text).collect()
        };
        let retained = fixture.transcript("agy-session", 20, "", "", "")?;
        let retained = retained["events"].as_array().ok_or(Error::NotFound)?;
        assert_eq!(texts(retained), shown, "{prompt:?}");

        fs::create_dir_all(fixture.paths.home())?;
        let database = fixture.paths.database();
        if let Some(parent) = database.parent() {
            fs::create_dir_all(parent)?;
        }
        fixture
            .database
            .execute("VACUUM INTO ?1", [database.to_string_lossy()])?;
        let live = crate::runtimes::ReadAdapter::Antigravity.read_chat(
            &path,
            "agy-session",
            crate::delivery::transcript::Window::Tail(20),
            Some((&fixture.paths, "unit")),
        )?;
        assert_eq!(texts(&live.events), shown, "{prompt:?}");
    }
    Ok(())
}

#[test]
fn transcript_finds_one_session_after_repeated_name_reuse() -> Result<()> {
    for by_id in [false, true] {
        let mut fixture = Fixture::new()?;
        let target = if by_id { "unit" } else { "original" };
        fixture.unit(target, "wanted")?;
        fixture.database.execute(
            "UPDATE retained_sessions SET name=?1",
            [if by_id { "renamed" } else { "unit" }],
        )?;
        fixture.file("wanted", &[message("wanted", "event", 1, "retained")])?;
        fixture.database.execute_batch(
            "UPDATE retained_sessions SET launch='f',observed=1;
             INSERT INTO retained_sessions SELECT unit,'b',runtime,session,name,host,cwd,env,NULL,0,2,2,NULL
                FROM retained_sessions WHERE launch='f';
             INSERT INTO retained_sessions SELECT unit,'a',runtime,session,name,host,cwd,env,path,0,3,3,NULL
                FROM retained_sessions WHERE launch='f';",
        )?;
        fixture.database.execute("WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<10001)
        INSERT INTO retained_sessions SELECT CASE WHEN ?1 THEN 'unit' ELSE 'past-'||i END,i,'claude',i,'unit','local','','{}',NULL,0,1,1,2 FROM n",[by_id])?;
        fixture.database.progress_handler(3000, Some(|| true))?;
        let result = fixture.transcript("wanted", 20, "", "", "")?;
        assert_eq!(result["session_id"], "wanted");
        assert_eq!(result["events"][0]["text"], "retained");
    }
    Ok(())
}
