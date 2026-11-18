use super::*;

fn database() -> Result<Connection> {
    let db = Connection::open_in_memory()?;
    db.execute_batch(crate::storage::SCHEMA)?;
    db.execute_batch(crate::units::store::SCHEMA)?;
    db.execute_batch(crate::observations::store::SCHEMA)?;
    db.execute("INSERT INTO runtime_observations VALUES('unit','launch','session','fixture',1,1,'{\"observation\":{\"activity\":\"idle\"}}')", [])?;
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
    assert_eq!(current(&db)?["title"], "Search result ordering");
    db.execute("UPDATE units SET session_id='second'", [])?;
    assert!(current(&db)?["title"].is_null());
    input(&db, "unit", "Add keyboard shortcuts")?;
    assert_eq!(current(&db)?["title"], "Add keyboard shortcuts");
    assert_eq!(
        read(&db, "unit", "session:session")?["title"],
        "Search result ordering"
    );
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
fn generated_work_is_bounded_and_manual_naming_cancels_it() -> Result<()> {
    let mut db = database()?;
    input(&db, "unit", "Fix search results")?;
    db.execute(
        "UPDATE conversation_titles SET first_reply='Synthetic reply'",
        [],
    )?;
    assert!(apply(&mut db, Request::Claim(vec!["fixture".into()]), 100)?.is_null());
    apply(&mut db, Request::Mode("generated".into()), 100)?;
    let work = apply(&mut db, Request::Claim(vec!["fixture".into()]), 100)?;
    assert_eq!(work["unit"], "unit");
    assert!(apply(&mut db, Request::Claim(vec!["fixture".into()]), 101)?.is_null());
    assert!(!apply(&mut db, Request::Claim(vec!["fixture".into()]), 160)?.is_null());
    assert!(apply(&mut db, Request::Claim(vec!["fixture".into()]), 220)?.is_null());
    manual(&db, "unit", Some("Manual choice".into()))?;
    apply(
        &mut db,
        Request::Finish {
            unit: "unit".into(),
            key: "session:session".into(),
            epoch: 0,
            title: "Generated fake title".into(),
        },
        221,
    )?;
    assert_eq!(current(&db)?["title"], "Manual choice");
    manual(&db, "unit", None)?;
    apply(
        &mut db,
        Request::Finish {
            unit: "unit".into(),
            key: "session:session".into(),
            epoch: 0,
            title: "Stale generated title".into(),
        },
        222,
    )?;
    assert_eq!(current(&db)?["title_source"], "local");
    apply(&mut db, Request::Mode("off".into()), 223)?;
    assert!(current(&db)?["title"].is_null());
    Ok(())
}

#[test]
fn fake_generated_result_is_published_and_survives_input() -> Result<()> {
    let mut db = database()?;
    input(&db, "unit", "Fix search results")?;
    apply(&mut db, Request::Mode("generated".into()), 1)?;
    db.execute(
        "UPDATE conversation_titles SET first_reply='Synthetic reply'",
        [],
    )?;
    apply(&mut db, Request::Claim(vec!["fixture".into()]), 1)?;
    apply(
        &mut db,
        Request::Finish {
            unit: "unit".into(),
            key: "session:session".into(),
            epoch: 0,
            title: "Improve search result ranking".into(),
        },
        2,
    )?;
    input(&db, "unit", "Next user message")?;
    assert_eq!(current(&db)?["title_source"], "generated");
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM events WHERE kind='unit.title_changed'",
            [],
            |row| row.get::<_, i64>(0)
        )?,
        2
    );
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
