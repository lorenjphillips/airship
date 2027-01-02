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
