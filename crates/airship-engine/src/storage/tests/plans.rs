use super::*;

pub(super) fn seed_observation(database: &Database) -> Result<()> {
    database.connection.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,created_at,updated_at,policy_revision) VALUES('generation','cache-operation','cache-request',1000,'external:fixture','hash',x'7b7d','start','succeeded','confirmed',1,1000,1000,0)", [])?;
    database.connection.execute("INSERT INTO units VALUES('cache-unit','fixture','local','{}','cache-launch','session','%1','live',NULL,2,1000,NULL,'cache-operation')", [])?;
    database.connection.execute("INSERT INTO unit_launches(id,operation_id,unit_id,phase,created_at) VALUES('cache-launch','cache-operation','cache-unit','released',1000)", [])?;
    Ok(())
}

#[test]
fn cached_transcript_upserts_reuse_one_plan() -> TestResult {
    use rusqlite::StatementStatus;
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    seed_observation(&database)?;
    let tx = database.connection.transaction()?;
    for run in 1..=256 {
        let mut statement = tx.prepare_cached(crate::observations::store::UPSERT_EVENT)?;
        assert_eq!(
            statement.execute(params!["cache-unit", "cache-launch", run % 8, run])?,
            1
        );
        assert_eq!(statement.get_status(StatementStatus::Run), run);
        assert_eq!(statement.get_status(StatementStatus::RePrepare), 0);
    }
    Ok(())
}

#[test]
fn active_unit_reads_skip_archived_units() -> TestResult {
    use crate::{config::permissions, install::uninstall, sessions};
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    let db = &mut database.connection;
    db.execute_batch(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<4096)
         INSERT INTO units SELECT i,'old','host-test','{}',i,NULL,NULL,'closed',NULL,1,1,2,'old' FROM n;",
    )?;
    db.progress_handler(4000, Some(|| true))?;
    assert!(permissions::units(db, "host-test")?.is_empty());
    assert!(!crate::runtimes::providers::in_use(db, "fixture")?);
    crate::observations::policy::queue_host_permissions(
        &db.transaction()?,
        &authorization(),
        "generation",
        "op",
        permissions::Mode::Ask,
        "next",
        1000,
    )?;
    sessions::apply(
        db,
        &fixture.paths,
        sessions::Request::Usage {
            host: "host-test".into(),
        },
        fixture.clock.now(),
    )?;
    db.execute("INSERT INTO units VALUES('current','live','host-test','{}','launch',NULL,NULL,'live',NULL,1,1,NULL,'start')", [])?;
    let result = uninstall::apply(
        db,
        &fixture.paths,
        &database._owner,
        uninstall::Request {
            authorization: authorization(),
            keep_data: true,
            dry_run: true,
            tmux: None,
        },
        fixture.clock.now(),
    )?;
    assert!(matches!(result, Err(error) if error.code == "units_running"));
    Ok(())
}

#[test]
fn publication_recovery_skips_applied_history() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    seed_operations(&database, "generation", 4096, "succeeded", "confirmed")?;
    database.connection.execute(
        "INSERT INTO config_publications SELECT id,'','','','applied',0 FROM operations",
        [],
    )?;
    database.connection.progress_handler(2000, Some(|| true))?;
    crate::config::write::recover(
        &mut database.connection,
        &fixture.paths,
        &database._owner,
        fixture.clock.now(),
    )?;
    use crate::config::write;
    database.connection.execute(
        "UPDATE config_publications SET phase='intent' WHERE operation='op-seed-4096'",
        [],
    )?;
    let now = fixture.clock.now();
    let request = write::Request {
        authorization: authorization(),
        generation: cursor(&database.connection)?.0.generation,
        key: RequestKey::generate(now)?,
        action: write::Action::Edit(write::Edit {
            key: "operator".into(),
            value: Some(serde_json::json!("fixture")),
            host: None,
        }),
        dry_run: false,
        cutpoint: None,
    };
    assert!(matches!(
        write::apply(
            &mut database.connection,
            &fixture.paths,
            &database._owner,
            request,
            now
        ),
        Err(Error::StoreBusy)
    ));
    Ok(())
}

#[test]
fn doctor_detects_operation_total_drift_and_offline_repair_restores_counts() -> TestResult {
    use crate::doctor::{Level, operation_totals};
    let fixture = Fixture::new()?;
    let home = fixture.paths.home();
    let uid = std::fs::metadata(home)?.uid();
    let database = fixture.database()?;
    seed_operations(&database, "first", 3, "succeeded", "confirmed")?;
    database.connection.execute(
        "UPDATE operations SET generation='second' WHERE id='op-seed-3'",
        [],
    )?;
    assert!(operation_totals(home, "host-test", uid).is_none());
    drop(database);
    let db = open_connection(fixture.paths.database(), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    for damage in [
        "UPDATE operation_totals SET total=1 WHERE generation='first'",
        "UPDATE operation_totals SET total=3 WHERE generation='first'",
        "DELETE FROM operation_totals WHERE generation='second'",
        "INSERT INTO operation_totals VALUES('stray',0)",
    ] {
        db.execute(damage, [])?;
        let owner = fixture.paths.acquire_owner()?;
        assert!(matches!(
            repair_operation_totals(home, uid),
            Err(Error::Paths(crate::paths::Error::OwnerBusy))
        ));
        let problem = operation_totals(home, "host-test", uid).ok_or("missing storage problem")?;
        assert_eq!(problem.area, "storage");
        assert_eq!(problem.level, Level::Fail);
        assert!(problem.remedy.is_some());
        drop(owner);
        assert_eq!(repair_operation_totals(home, uid)?, 2);
        assert!(operation_totals(home, "host-test", uid).is_none());
        assert_eq!(generation_counts(&db, "first")?, (2, 0));
        assert_eq!(generation_counts(&db, "second")?, (1, 0));
    }
    db.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,kind,phase,outcome,revision,created_at,updated_at,policy_revision)
        VALUES('first','new','new',0,'external:fixture','hash','ask','succeeded','confirmed',1,0,0,0)", [])?;
    assert_eq!(generation_counts(&db, "first")?, (3, 0));
    db.execute(
        "UPDATE operations SET generation='second' WHERE id='new'",
        [],
    )?;
    assert_eq!(generation_counts(&db, "first")?, (2, 0));
    assert_eq!(generation_counts(&db, "second")?, (2, 0));
    db.execute("DELETE FROM operations WHERE id='op-seed-3'", [])?;
    assert_eq!(generation_counts(&db, "second")?, (1, 0));
    assert_eq!(total_operation_count(&db)?, 3);
    assert!(operation_totals(home, "host-test", uid).is_none());
    Ok(())
}

#[test]
fn operation_counts_skip_completed_history() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    let generation = cursor(&database.connection)?.0.generation;
    seed_operations(&database, &generation, 10001, "succeeded", "confirmed")?;
    let db = &mut database.connection;
    db.progress_handler(1000, Some(|| true))?;
    assert_eq!(total_operation_count(db)?, 10001);
    assert_eq!(active_operation_count(db)?, 0);
    assert_eq!(generation_counts(db, &generation)?, (10001, 0));
    Ok(())
}

#[test]
fn operation_counts_follow_outcomes_and_generation_changes_atomically() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    seed_operations(&database, "first", 1, "running", "confirmed")?;
    let db = &mut database.connection;
    for (kind, phase, outcome, expected) in [
        ("start", "running", "confirmed", 1),
        ("start", "succeeded", "unknown", 1),
        ("start", "failed", "unknown", 1),
        ("start", "cancelled", "unknown", 1),
        ("start", "cancelled", "confirmed", 0),
        ("start", "delivery_unknown", "unknown", 1),
        ("send", "delivery_unknown", "unknown", 0),
        ("send", "cancelled", "unknown", 0),
        ("send", "failed", "unknown", 1),
        ("send", "failed", "confirmed", 0),
        ("send", "running", "confirmed", 1),
    ] {
        db.execute(
            "UPDATE operations SET kind=?1,phase=?2,outcome=?3",
            params![kind, phase, outcome],
        )?;
        assert_eq!(active_operation_count(db)?, expected);
        assert_eq!(generation_counts(db, "first")?, (1, expected));
    }
    let tx = db.transaction()?;
    tx.execute("UPDATE operations SET generation='second'", [])?;
    assert_eq!(generation_counts(&tx, "first")?, (0, 0));
    assert_eq!(generation_counts(&tx, "second")?, (1, 1));
    assert_eq!(active_operation_count(&tx)?, 1);
    tx.execute("DELETE FROM operations", [])?;
    assert_eq!(generation_counts(&tx, "second")?, (0, 0));
    tx.rollback()?;
    assert_eq!(generation_counts(db, "first")?, (1, 1));
    Ok(())
}

#[test]
fn existing_store_gets_operation_totals_and_pending_titles_once() -> TestResult {
    let fixture = Fixture::new()?;
    let database = fixture.database()?;
    assert_eq!(total_operation_count(&database.connection)?, 0);
    let db = &database.connection;
    db.execute_batch("INSERT INTO retained_sessions VALUES('unit','launch','fixture','session','name','local','','{}','history',0,1,1,2);
        UPDATE retained_session_state SET seeded=1;
        DROP TABLE title_backfill;
        DROP TRIGGER operation_added;
        DROP TRIGGER operation_removed;
        DROP TRIGGER operation_moved;
        DROP INDEX operations_active;
        DROP TABLE operation_totals;")?;
    seed_operations(&database, "first", 3, "failed", "unknown")?;
    db.execute(
        "UPDATE operations SET generation='second',outcome='confirmed' WHERE id='op-seed-3'",
        [],
    )?;
    drop(database);
    let home = fixture.paths.home();
    let uid = std::fs::metadata(home)?.uid();
    let pending =
        crate::doctor::operation_totals(home, "host-test", uid).ok_or("missing setup check")?;
    assert_eq!(pending.id, "storage.operation_totals_pending");
    assert!(pending.remedy.is_some());
    assert!(matches!(
        repair_operation_totals(home, uid),
        Err(Error::OperationTotalsPending)
    ));
    let connection = open_connection(fixture.paths.database(), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let db = &connection;
    assert!(!db.table_exists(None, "operation_totals")?);
    initialize_schema(db)?;
    assert!(crate::doctor::operation_totals(home, "host-test", uid).is_none());
    assert_eq!(generation_counts(db, "first")?, (2, 2));
    assert_eq!(generation_counts(db, "second")?, (1, 0));
    assert_eq!(total_operation_count(db)?, 3);
    assert_eq!(active_operation_count(db)?, 2);
    assert_eq!(
        db.execute(
            "DELETE FROM title_backfill WHERE session='session' AND pending=1",
            []
        )?,
        1
    );
    for id in ["legacy-a", "legacy-b"] {
        db.execute(
            "INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,result,created_at,updated_at,policy_revision)
             VALUES('second',?1,?1,0,'external:fixture','hash',x'7b7d','ask','succeeded','confirmed',1,'{}',0,0,0)",
            [id],
        )?;
    }
    db.execute("DELETE FROM operations WHERE id='op-seed-3'", [])?;
    db.execute(
        "UPDATE operations SET generation='second' WHERE id='op-seed-1'",
        [],
    )?;
    initialize_schema(db)?;
    assert_eq!(generation_counts(db, "first")?, (1, 1));
    assert_eq!(generation_counts(db, "second")?, (3, 1));
    assert_eq!(total_operation_count(db)?, 4);
    assert_eq!(active_operation_count(db)?, 2);
    assert_eq!(
        db.execute("DELETE FROM title_backfill WHERE session='session'", [])?,
        0
    );
    db.execute(
        "UPDATE retained_sessions SET offset=2 WHERE session='session'",
        [],
    )?;
    assert_eq!(
        db.execute(
            "DELETE FROM title_backfill WHERE session='session' AND pending=1",
            []
        )?,
        1
    );
    Ok(())
}
