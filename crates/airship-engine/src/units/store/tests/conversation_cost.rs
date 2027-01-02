use super::*;
use crate::units::conversation;

fn plan(connection: &Connection, unit: &str, launch: &str) -> Result<Vec<String>> {
    let mut statement = connection.prepare(&format!(
        "EXPLAIN QUERY PLAN {}",
        conversation::FRESH_LAUNCH
    ))?;
    Ok(statement
        .query_map(params![unit, launch], |row| row.get::<_, String>(3))?
        .collect::<std::result::Result<Vec<_>, _>>()?)
}

#[test]
fn conversation_state_does_not_scan_the_job_history() -> Result<()> {
    let mut connection = database()?;
    let Reply::Accepted { unit, .. } = apply(
        &mut connection,
        Request::Begin(Box::new(begin_request("fixture")?)),
        1000,
    )?
    else {
        return Err(Error::Closed);
    };
    connection.execute_batch("PRAGMA foreign_keys=OFF")?;
    connection.execute(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<300) INSERT INTO unit_jobs SELECT 'history-'||i,'unit-'||i,'start','launch-'||i,json_object('launch',json_object('mode','tui','prompt',printf('%.*c',4096,'x'))),'finished' FROM n",
        [],
    )?;
    let indexed = plan(&connection, &unit.id, &unit.launch_id)?;
    assert!(
        indexed.iter().any(|step| step.contains("unit_jobs_launch")),
        "{indexed:?}"
    );
    assert!(
        indexed.iter().all(|step| !step.starts_with("SCAN j")),
        "{indexed:?}"
    );
    let fast = conversation::read(&connection, &unit.id, &unit.launch_id)?;
    connection.execute("DROP INDEX unit_jobs_launch", [])?;
    assert!(
        plan(&connection, &unit.id, &unit.launch_id)?
            .iter()
            .any(|step| step.starts_with("SCAN j"))
    );
    let slow = conversation::read(&connection, &unit.id, &unit.launch_id)?;
    assert_eq!(
        (
            fast.fresh_launch,
            fast.input_seen,
            fast.history_seen,
            fast.transcript_bound
        ),
        (
            slow.fresh_launch,
            slow.input_seen,
            slow.history_seen,
            slow.transcript_bound
        )
    );
    Ok(())
}

#[test]
fn runner_start_records_its_request_without_a_recent_project() -> Result<()> {
    let mut connection = database()?;
    let mut request = begin_request("runner")?;
    let specification = request.spec.as_mut().ok_or(Error::Closed)?;
    specification.runner = Some(Runner {
        argv: vec!["/fixture/runner".into()],
        directory: "/fixture".into(),
        specification: serde_json::json!({}),
        login_shell: None,
        failure: None,
    });
    request.payload = serde_json::json!({"command":"start","arguments":{"name":"runner","request_id":"0f8fad5b-d9cb-469f-a165-70867728950e"}});
    apply(&mut connection, Request::Begin(Box::new(request)), 1000)?;
    let recorded: (i64, i64) = connection.query_row(
        "SELECT (SELECT count(*) FROM launch_requests),(SELECT count(*) FROM launch_recents)",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!(recorded, (1, 0));
    Ok(())
}

#[test]
fn saved_specs_beyond_the_earlier_size_limits_still_read() -> Result<()> {
    let mut connection = database()?;
    let padding = "x".repeat(5700 * 1024);
    for index in 0..3 {
        let mut request = begin_request(&format!("fixture-{index}"))?;
        request.slots = 4;
        if let Some(spec) = request.spec.as_mut() {
            spec.tags.insert("padding".into(), padding.clone());
        }
        apply(&mut connection, Request::Begin(Box::new(request)), 1000)?;
    }
    let snapshot = snapshot(&connection)?;
    assert_eq!(snapshot.units.len(), 3);
    assert_eq!(snapshot.launches.len(), 3);
    assert_eq!(snapshot.jobs.len(), 3);
    Ok(())
}

#[test]
fn snapshot_orders_units_by_name_and_launches_by_creation_time_with_id_ties() -> Result<()> {
    let connection = database()?;
    let spec = serde_json::to_string(&begin_request("fixture")?.spec)?;
    for (id, name, created, closed) in [
        ("c", "alpha", 2, None),
        ("b", "zulu", 2, None),
        ("a", "alpha", 10, Some(20)),
        ("d", "beta", 1, None),
    ] {
        connection.execute(
            "INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,kind,phase,outcome,revision,created_at,updated_at,policy_revision) VALUES('generation',?1,?1,1,'fixture','fixture','start','succeeded','confirmed',1,1,1,0)",
            [id],
        )?;
        connection.execute(
            "INSERT INTO units VALUES(?1,?2,'host-test',?3,?1,NULL,NULL,?4,NULL,1,1,?5,?1)",
            params![
                id,
                name,
                spec,
                if closed.is_some() {
                    "closed"
                } else {
                    "stopped"
                },
                closed
            ],
        )?;
        connection.execute(
            "INSERT INTO unit_launches(id,operation_id,unit_id,phase,created_at) VALUES(?1,?1,?1,'released',?2)",
            params![id, created],
        )?;
    }
    let snapshot = snapshot(&connection)?;
    let units: Vec<_> = snapshot.units.iter().map(|unit| unit.id.as_str()).collect();
    let launches: Vec<_> = snapshot
        .launches
        .iter()
        .map(|launch| launch.id.as_str())
        .collect();
    assert_eq!(units, ["c", "d", "b"]);
    assert_eq!(launches, ["d", "b", "c"]);
    Ok(())
}

#[test]
fn verification_skips_closed_owners_and_their_steps() -> Result<()> {
    let mut db = database()?;
    let unit = live(&mut db, "current")?;
    let root = storage::load_launch_root(&db, &unit.id, &unit.launch_id)?.ok_or(Error::Closed)?;
    db.execute_batch(
        "WITH RECURSIVE ids(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM ids WHERE i<10001)
         INSERT INTO units SELECT 'past-'||i,'past','host',spec,'past-'||i,NULL,NULL,'closed',NULL,1,1,2,operation_id FROM ids CROSS JOIN units;
         INSERT INTO launch_roots SELECT launch_id,id,43,'ticks:2','fixture',1000,1000,'[null,false,false]',1 FROM units WHERE closed IS NOT NULL;
         INSERT INTO unit_launches(id,operation_id,unit_id,phase,root_launch,created_at)
         SELECT launch_id,operation_id,id,'released',launch_id,1 FROM units WHERE closed IS NOT NULL;
         INSERT INTO unit_stop_evidence SELECT launch_id,'[]' FROM units WHERE closed IS NOT NULL;
         INSERT INTO runner_steps SELECT id,'run',1,launch_id,0,'{}',1 FROM units WHERE closed IS NOT NULL;"
    )?;
    initialize(&db)?;
    db.progress_handler(10000, Some(|| true))?;
    initialize(&db)?;
    db.progress_handler(0, None::<fn() -> bool>)?;
    db.execute(
        "INSERT INTO unit_stop_pids SELECT launch,43 FROM unit_stop_evidence",
        [],
    )?;
    db.progress_handler(10000, Some(|| true))?;
    assert_eq!(verification_roots(&db)?, [root.managed()?]);
    Ok(())
}

#[test]
fn offline_lookup_and_stop_pid_backfill_on_a_previous_store() -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let mut db = database()?;
    let unit = live(&mut db, "fixture")?;
    let mut root =
        storage::load_launch_root(&db, &unit.id, &unit.launch_id)?.ok_or(Error::Closed)?;
    db.execute_batch(
        "DROP TRIGGER stop_evidence_insert; DROP TRIGGER stop_evidence_update; DROP TRIGGER stop_evidence_delete;
         DROP TABLE unit_stop_pids; DROP INDEX stop_evidence_null; DROP INDEX launch_roots_pid; DROP INDEX invalid_root;
         WITH past(id) AS (VALUES ('a'),('b'),('bad'))
         INSERT INTO unit_launches(id,operation_id,unit_id,phase,created_at)
         SELECT past.id,operation_id,units.id,'released',1 FROM past CROSS JOIN units;
         INSERT INTO unit_stop_evidence VALUES('bad','{');",
    )?;
    let mut member = |launch: &str, pid| {
        root.launch_id = launch.into();
        root.pid = pid;
        serde_json::json!({"root":root,"parent":42,"group":1,"session":1})
    };
    db.execute(
        "INSERT INTO unit_stop_evidence VALUES('a',?1),('b',?2)",
        params![
            serde_json::to_string(&[member("a", 43), member("a", 45)])?,
            serde_json::to_string(&[member("b", 44)])?,
        ],
    )?;
    let home = std::env::temp_dir().join(format!("airship-backfill-{}", random_hex(16)?));
    std::fs::create_dir_all(home.join("state"))?;
    let path = home.join("state/control.sqlite3");
    db.backup("main", &path, rusqlite::backup::NO_PROGRESS)?;
    let uid = std::fs::metadata(&home)?.uid();
    assert_eq!(storage::read_launch_roots(&home, uid, &[42])?.len(), 1);
    Connection::open(&path)?.execute_batch("UPDATE launch_roots SET pid='text'")?;
    assert!(storage::read_launch_roots(&home, uid, &[42]).is_err());
    for _ in 0..2 {
        let mut db = Connection::open(&path)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        storage::initialize_schema(&tx)?;
        tx.commit()?;
        let indexed: String = db.query_row(
            "SELECT group_concat(launch||'='||pid ORDER BY launch,pid) FROM unit_stop_pids",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(indexed, "a=43,a=45,b=44,bad=-1");
    }
    std::fs::remove_dir_all(home)?;
    Ok(())
}

#[test]
fn initialization_reconciles_replaced_stop_evidence_transactionally() -> Result<()> {
    let mut db = database()?;
    live(&mut db, "fixture")?;
    let placeholder = |db: &Connection| {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM unit_stop_pids WHERE launch IS NULL AND pid=-1)",
            [],
            |row| row.get::<_, bool>(0),
        )
    };
    db.execute_batch(
        "INSERT INTO unit_stop_evidence VALUES(NULL,'[]'),(NULL,'[]'),(NULL,'[]');
         UPDATE unit_stop_evidence SET launch=(SELECT launch_id FROM units) WHERE rowid=1;",
    )?;
    assert!(placeholder(&db)?);
    initialize(&db)?;
    assert!(placeholder(&db)?);
    db.execute_batch("DELETE FROM unit_stop_evidence WHERE rowid=2")?;
    assert!(placeholder(&db)?);
    let replace =
        "REPLACE INTO unit_stop_evidence(rowid,launch,payload) SELECT 3,launch_id,'[]' FROM units";
    let tx = db.transaction()?;
    tx.execute_batch(replace)?;
    initialize(&tx)?;
    assert_eq!(verification_roots(&tx)?.len(), 1);
    tx.rollback()?;
    assert!(placeholder(&db)?);
    assert!(verification_roots(&db).is_err());
    db.execute_batch(replace)?;
    let tx = db.transaction()?;
    initialize(&tx)?;
    tx.commit()?;
    assert_eq!(verification_roots(&db)?.len(), 1);
    Ok(())
}

#[test]
fn candidates_parse_launch_and_detached_starts_and_reject_unindexable_payloads() -> Result<()> {
    let mut db = database()?;
    let unit = live(&mut db, "fixture")?;
    let mut root =
        storage::load_launch_root(&db, &unit.id, &unit.launch_id)?.ok_or(Error::Closed)?;
    db.execute_batch("UPDATE units SET phase='closed',closed=1")?;
    let candidates = |pid| read::verification_roots(&db, &RootQuery::Pids(vec![pid]));
    for (start, canonical) in [
        ("ticks:+0002", Some("ticks:2")),
        ("time:0002:+003", Some("time:2:3")),
        ("Ticks:2", None),
        ("ticks:++2", None),
        ("time:2:3abc", None),
        ("ticks:18446744073709551616", None),
    ] {
        db.execute_batch("DELETE FROM unit_stop_evidence")?;
        db.execute("UPDATE launch_roots SET native_start=?1", [start])?;
        if canonical.is_none() {
            assert!(candidates(42).is_err());
            db.execute_batch("UPDATE launch_roots SET native_start='ticks:1'")?;
        }
        root.native_start = start.into();
        root.pid = 43;
        let payload = serde_json::json!([{"root":root,"parent":42,"group":1,"session":1}]);
        db.execute(
            "INSERT OR REPLACE INTO unit_stop_evidence VALUES(?1,?2)",
            params![unit.launch_id, payload.to_string()],
        )?;
        if canonical.is_some() {
            assert_eq!(candidates(44)?, candidates(42)?);
        }
        initialize(&db)?;
        if let Some(expected) = canonical {
            root.native_start = expected.into();
            let member = root.managed()?;
            let roots = candidates(43)?;
            assert_eq!(roots, candidates(42)?);
            assert!(roots[0].launch_id.is_empty());
            assert_eq!(roots[0].process.start, member.process.start);
            assert_eq!(roots[0].known_descendants, [member.process]);
        } else {
            assert!(candidates(43).is_err());
        }
        assert!(candidates(44)?.is_empty());
    }
    for payload in ["{", "[]\0garbage", "[{}]", r#"[{"root":{"pid":"42"}}]"#] {
        db.execute("UPDATE unit_stop_evidence SET payload=?1", [payload])?;
        assert!(matches!(candidates(44), Err(Error::Json(_))));
        initialize(&db)?;
        assert!(matches!(candidates(44), Err(Error::Json(_))));
    }
    db.execute_batch("UPDATE unit_stop_evidence SET launch=NULL,payload='[]'")?;
    assert!(candidates(44).is_err());
    initialize(&db)?;
    assert!(candidates(44).is_err());
    db.execute_batch("DELETE FROM unit_stop_evidence")?;
    assert!(candidates(44)?.is_empty());
    db.execute_batch(
        "INSERT INTO unit_stop_evidence VALUES(NULL,'[]'); DELETE FROM unit_stop_pids",
    )?;
    assert!(candidates(44).is_err());
    db.execute_batch("DELETE FROM unit_stop_evidence")?;
    db.execute_batch("INSERT INTO unit_stop_pids VALUES(NULL,43)")?;
    assert!(candidates(44).is_err());
    Ok(())
}

pub(super) fn seed_released_holds(connection: &Connection) -> Result<()> {
    connection.execute(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<4096)
         INSERT INTO runner_step_holds SELECT unit,'archived-'||i,launch,1,payload,NULL
         FROM runner_step_holds CROSS JOIN n WHERE released=0",
        [],
    )?;
    Ok(())
}
