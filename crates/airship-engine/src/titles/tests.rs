use super::*;

fn database() -> Result<Connection> {
    let db = crate::storage::open_connection(":memory:", rusqlite::OpenFlags::default())?;
    db.execute_batch(crate::storage::SCHEMA)?;
    db.execute_batch(crate::units::store::SCHEMA)?;
    db.execute_batch(crate::observations::store::SCHEMA)?;
    db.execute("INSERT INTO units VALUES('unit','fixture','local','{\"runtime\":\"fixture\"}','launch','session','%1','live',NULL,1,1,NULL,'operation')", [])?;
    Ok(db)
}

fn current(db: &Connection) -> Result<Value> {
    read(db, "unit", &key(db, "unit")?)
}

#[test]
fn precedence_clear_and_new_conversation() -> Result<()> {
    let db = database()?;
    input(&db, "unit", "fix search results")?;
    assert_eq!(current(&db)?["title"], "Fix search results");
    db.execute(
        "UPDATE conversation_titles SET generated='Improve search result ordering'",
        [],
    )?;
    assert_eq!(current(&db)?["title_source"], "generated");
    observe(&db, "unit", &[], Some("Search result ordering"), 100)?;
    assert_eq!(current(&db)?["title_source"], "runtime");
    manual(&db, "unit", Some("My chosen title".into()))?;
    input(&db, "unit", "different message")?;
    observe(&db, "unit", &[], Some("Another runtime title"), 100)?;
    assert_eq!(current(&db)?["title"], "My chosen title");
    manual(&db, "unit", None)?;
    assert_eq!(current(&db)?["title"], "Another runtime title");
    db.execute("UPDATE units SET session_id='second'", [])?;
    assert!(current(&db)?["title"].is_null());
    input(&db, "unit", "Add keyboard shortcuts")?;
    assert_eq!(current(&db)?["title"], "Add keyboard shortcuts");
    assert_eq!(
        read(&db, "unit", "session:session")?["title"],
        "Another runtime title"
    );
    Ok(())
}

#[test]
fn stored_generated_names_fall_back_while_chosen_names_stay() -> Result<()> {
    let db = database()?;
    input(&db, "unit", "fix search results")?;
    observe(&db, "unit", &[], Some("sample-1a2b3c"), 100)?;
    assert_eq!(
        current(&db)?,
        json!({"title":"Fix search results","title_source":"local"})
    );
    observe(&db, "unit", &[], Some("release-lead"), 101)?;
    assert_eq!(current(&db)?["title"], "release-lead");
    manual(&db, "unit", Some("sample-1a2b3c".into()))?;
    assert_eq!(current(&db)?["title_source"], "manual");
    for name in [
        "thread-0f9c30",
        "lane-02218771",
        "thread-0123456789abcdef0123456789abcdef",
    ] {
        assert!(placeholder(name), "{name}");
    }
    for name in [
        "orch-core",
        "review-37",
        "Fix issue-123456",
        "-1a2b3c",
        "facade",
        "fix-facade",
    ] {
        assert!(!placeholder(name), "{name}");
    }
    Ok(())
}

#[test]
fn provisional_name_binds_once_and_survives_reopen() -> Result<()> {
    let db = database()?;
    db.execute("UPDATE units SET session_id=NULL", [])?;
    manual(&db, "unit", Some("Pending conversation".into()))?;
    db.execute("UPDATE units SET session_id='session'", [])?;
    input(&db, "unit", "First message")?;
    assert_eq!(current(&db)?["title"], "Pending conversation");
    let path = std::env::temp_dir().join(format!(
        "airship-title-{}.sqlite",
        crate::operations::random_hex(12)?
    ));
    let result = (|| {
        let mut file = Connection::open(&path)?;
        rusqlite::backup::Backup::new(&db, &mut file)?.run_to_completion(
            100,
            std::time::Duration::from_millis(1),
            None,
        )?;
        drop(file);
        let reopened = Connection::open(&path)?;
        assert_eq!(current(&reopened)?["title_source"], "manual");
        reopened.execute("UPDATE units SET session_id='second'", [])?;
        input(&reopened, "unit", "Second conversation")?;
        assert_eq!(current(&reopened)?["title_source"], "local");
        Ok(())
    })();
    std::fs::remove_file(path)?;
    result
}

#[test]
fn generated_work_fails_closed_and_purges_legacy_seeds() -> Result<()> {
    let mut db = database()?;
    input(&db, "unit", "Fix search results")?;
    db.execute("UPDATE conversation_titles SET first_user='Synthetic secret',first_reply='Synthetic reply'", [])?;
    for mode in ["generated", "off", "local"] {
        apply(&mut db, Request::Mode(mode.into()), 100)?;
        assert!(
            apply(
                &mut db,
                Request::Claim(vec!["fixture".into(), "claude".into()]),
                100
            )?
            .is_null()
        );
        assert_eq!(
            apply(
                &mut db,
                Request::Valid {
                    unit: "unit".into(),
                    key: "session:session".into(),
                    epoch: 0
                },
                100
            )?,
            false
        );
        apply(
            &mut db,
            Request::Finish {
                unit: "unit".into(),
                key: "session:session".into(),
                epoch: 0,
                title: "Unsolicited generated title".into(),
            },
            101,
        )?;
    }
    assert_eq!(current(&db)?["title_source"], "local");
    assert_eq!(db.query_row("SELECT count(*) FROM conversation_titles WHERE first_user IS NOT NULL OR first_reply IS NOT NULL", [], |row| row.get::<_,i64>(0))?, 0);
    Ok(())
}

#[test]
fn off_binding_preserves_manual_and_cancelled_state() -> Result<()> {
    let mut db = database()?;
    db.execute("UPDATE units SET session_id=NULL", [])?;
    apply(&mut db, Request::Mode("off".into()), 1)?;
    manual(&db, "unit", Some("Chosen title".into()))?;
    db.execute("UPDATE units SET session_id='session'", [])?;
    bind(&db, "unit")?;
    assert_eq!(current(&db)?["title"], "Chosen title");
    manual(&db, "unit", None)?;
    assert_eq!(export(&db, "unit")?["attempts"], 2);
    assert_eq!(export(&db, "unit")?["epoch"], 2);
    Ok(())
}

#[test]
fn moved_manual_restores_all_automatic_candidates_and_native_clear() -> Result<()> {
    let db = database()?;
    input(&db, "unit", "Fix search results")?;
    observe(&db, "unit", &[], Some("Native custom title"), 1)?;
    manual(&db, "unit", Some("Chosen title".into()))?;
    let saved = export(&db, "unit")?;
    db.execute("UPDATE units SET session_id='second'", [])?;
    import(&db, "unit", &saved)?;
    manual(&db, "unit", None)?;
    assert_eq!(current(&db)?["title"], "Native custom title");
    observe(&db, "unit", &[], Some(""), 2)?;
    assert_eq!(current(&db)?["title"], "Fix search results");
    Ok(())
}

#[test]
fn greeting_refines_without_retaining_raw_text() -> Result<()> {
    let db = database()?;
    input(&db, "unit", "hello")?;
    input(&db, "unit", "Fix search results")?;
    assert_eq!(current(&db)?["title"], "Fix search results");
    Ok(())
}

#[test]
fn first_usable_input_in_a_batch_names_the_conversation() -> Result<()> {
    let db = database()?;
    let said = |id: &str, text: &str| crate::runtimes::TranscriptEvent {
        id: id.into(),
        ts: 1.0,
        kind: "user".into(),
        text: text.into(),
        truncated: false,
        model: None,
        tool: None,
        attachments: None,
    };
    let batch = [
        said("first", "hi"),
        said("second", "Fix search results"),
        said("third", "Add keyboard shortcuts"),
    ];
    assert!(observe(&db, "unit", &batch, None, 1)?);
    assert_eq!(current(&db)?["title"], "Fix search results");
    assert!(!observe(&db, "unit", &batch[2..], None, 2)?);
    assert_eq!(current(&db)?["title_source"], "local");
    Ok(())
}

#[test]
fn moved_title_and_old_transcript_backfill_preserve_conversation_identity() -> Result<()> {
    let db = database()?;
    import(
        &db,
        "unit",
        &json!({"title":"Chosen conversation title","title_source":"manual"}),
    )?;
    assert_eq!(current(&db)?["title"], "Chosen conversation title");
    db.execute("UPDATE units SET session_id='second'", [])?;
    let event = crate::runtimes::TranscriptEvent {
        id: "first".into(),
        ts: 1.0,
        kind: "user".into(),
        text: "Fix old search behavior".into(),
        truncated: false,
        model: None,
        tool: None,
        attachments: None,
    };
    observe(&db, "unit", &[event], None, 1000)?;
    assert_eq!(current(&db)?["title"], "Fix old search behavior");
    assert_eq!(
        db.query_row(
            "SELECT attempts FROM conversation_titles WHERE key='session:second'",
            [],
            |row| row.get::<_, i64>(0)
        )?,
        2
    );
    assert_eq!(
        read(&db, "unit", "session:session")?["title_source"],
        "manual"
    );
    Ok(())
}

fn retained() -> Result<Connection> {
    let db = database()?;
    db.execute_batch(crate::sessions::SCHEMA)?;
    db.execute("INSERT INTO retained_sessions(unit,launch,runtime,session,name,host,cwd,env,started,observed) VALUES('unit','launch','claude','session','fixture','local','/fixture','{}',1,1)", [])?;
    Ok(db)
}

#[tokio::test(start_paused = true)]
async fn missing_transcript_finishes_until_path_changes() -> Result<()> {
    let mut db = retained()?;
    let start = tokio::time::Instant::now();
    db.execute_batch(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<4096)
         INSERT INTO title_backfill(unit,session,runtime,path,pending)
         SELECT 'old',i,'fixture','',0 FROM n;",
    )?;
    db.progress_handler(2000, Some(|| true))?;
    assert!(apply(&mut db, Request::NextBackfill, 0)?.is_null());
    assert!(apply(&mut db, Request::Backfill, 0)?.is_null());
    db.progress_handler(0, None::<fn() -> bool>)?;
    let path = transcript_path()?;
    observe(&db, "unit", &[], Some("Earlier title"), 0)?;
    db.execute(
        "UPDATE retained_sessions SET path=?1",
        [path.to_string_lossy().as_ref()],
    )?;
    apply(&mut db, Request::Backfill, 0)?;
    assert!(apply(&mut db, Request::NextBackfill, 0)?.is_null());
    let content =
        json!({"type":"custom-title","sessionId":"session","customTitle":"Historical native name"})
            .to_string();
    std::fs::write(&path, content)?;
    tokio::time::advance(std::time::Duration::from_secs(3600)).await;
    let now = start.elapsed().as_secs();
    let before = db.total_changes();
    apply(&mut db, Request::Backfill, now)?;
    assert_eq!(db.total_changes(), before);
    assert_eq!(current(&db)?["title"], "Earlier title");
    let moved = path.with_extension("moved");
    std::fs::rename(path, &moved)?;
    db.execute(
        "UPDATE retained_sessions SET path=?1",
        [moved.to_string_lossy().as_ref()],
    )?;
    apply(&mut db, Request::Backfill, now)?;
    assert_eq!(current(&db)?["title"], "Historical native name");
    let length = std::fs::metadata(&moved)?.len();
    std::fs::remove_file(&moved)?;
    db.execute(
        "UPDATE retained_sessions SET offset=?1",
        [storage::db(length)?],
    )?;
    apply(&mut db, Request::Backfill, now)?;
    assert!(apply(&mut db, Request::NextBackfill, now)?.is_null());
    let later = json!({"type":"custom-title","sessionId":"session","customTitle":"New title"});
    let resumed = format!("{}{later}\n", "x".repeat(length as usize));
    std::fs::write(&moved, &resumed)?;
    db.execute(
        "UPDATE retained_sessions SET offset=?1",
        [resumed.len() as i64],
    )?;
    apply(&mut db, Request::Backfill, now)?;
    std::fs::remove_file(moved)?;
    assert_eq!(current(&db)?["title"], "New title");
    assert!(apply(&mut db, Request::NextBackfill, now)?.is_null());
    Ok(())
}

fn transcript_path() -> Result<std::path::PathBuf> {
    Ok(std::env::temp_dir().join(format!(
        "airship-title-backfill-{}.jsonl",
        crate::operations::random_hex(12)?
    )))
}

#[tokio::test(start_paused = true)]
async fn backfill_skips_the_entire_oversized_line_and_reads_later_turns() -> Result<()> {
    let mut db = retained()?;
    let path = transcript_path()?;
    let first =
        json!({"type":"user","sessionId":"session","message":{"content":"Improve search results"}});
    let oversized =
        json!({"type":"custom-title","sessionId":"session","customTitle":"Skipped title"});
    let second =
        json!({"type":"user","sessionId":"session","message":{"content":"Sort results by date"}});
    let title = json!({"type":"ai-title","sessionId":"session","aiTitle":"Search ordering"});
    std::fs::write(
        &path,
        format!(
            "{first}\n{}{oversized}\n{second}\n{title}\n",
            " ".repeat(200 * 1024)
        ),
    )?;
    db.execute(
        "UPDATE retained_sessions SET path=?1",
        [path.to_string_lossy().as_ref()],
    )?;
    let start = tokio::time::Instant::now();
    for step in 0..8 {
        let now = start.elapsed().as_secs();
        if apply(&mut db, Request::NextBackfill, now)?.is_null() {
            break;
        }
        apply(&mut db, Request::Backfill, now)?;
        if step == 0 {
            db.execute_batch("ALTER TABLE title_backfill DROP COLUMN skipping")?;
            crate::sessions::seed(&db)?;
        }
        if step < 3 {
            assert_eq!(current(&db)?["title"], "Improve search results");
        }
        tokio::time::advance(std::time::Duration::from_secs(5)).await;
    }
    std::fs::remove_file(path)?;
    assert_eq!(current(&db)?["title"], "Search ordering");
    assert!(apply(&mut db, Request::NextBackfill, start.elapsed().as_secs())?.is_null());
    Ok(())
}

#[test]
fn oversized_first_record_cannot_supply_another_sessions_title() -> Result<()> {
    let mut db = retained()?;
    let path = transcript_path()?;
    let header =
        json!({"type":"session_meta","payload":{"id":"other","padding":"x".repeat(200 * 1024)}});
    let user = json!({"type":"event_msg","payload":{"type":"user_message","message":"Sort search results"}});
    std::fs::write(&path, format!("{header}\n{user}\n"))?;
    db.execute(
        "UPDATE retained_sessions SET runtime='codex',path=?1",
        [path.to_string_lossy().as_ref()],
    )?;
    apply(&mut db, Request::Backfill, 0)?;
    std::fs::remove_file(path)?;
    assert!(apply(&mut db, Request::NextBackfill, 0)?.is_null());
    assert!(current(&db)?["title"].is_null());
    Ok(())
}

#[test]
fn unreadable_transcript_retries_after_an_hour() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut db = retained()?;
    let path = transcript_path()?;
    let title =
        json!({"type":"custom-title","sessionId":"session","customTitle":"Search ordering"});
    std::fs::write(&path, title.to_string())?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000))?;
    if std::fs::File::open(&path).is_ok() {
        std::fs::remove_file(path)?;
        return Ok(());
    }
    db.execute(
        "UPDATE retained_sessions SET path=?1",
        [path.to_string_lossy().as_ref()],
    )?;
    apply(&mut db, Request::Backfill, 100)?;
    assert_eq!(apply(&mut db, Request::NextBackfill, 100)?, 3600);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    apply(&mut db, Request::Backfill, 3700)?;
    std::fs::remove_file(path)?;
    assert_eq!(current(&db)?["title"], "Search ordering");
    assert!(apply(&mut db, Request::NextBackfill, 3700)?.is_null());
    Ok(())
}
