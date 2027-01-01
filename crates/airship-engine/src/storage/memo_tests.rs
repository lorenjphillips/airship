use super::*;
use std::os::unix::fs::MetadataExt;

fn ask(database: &mut Database, request: DbRequest) -> Result<DbReply> {
    let charge = RequestCharge::reserve(&request, &Arc::new(AtomicUsize::new(0)))?;
    let (reply, result) = oneshot::channel();
    database.handle(Envelope {
        request,
        reply: Reply(reply),
        charge,
    });
    result.blocking_recv().map_err(|_| Error::Closed)?.result
}

fn listings() -> [DbRequest; 4] {
    [
        DbRequest::Moves(crate::moves::Request::List { active_only: true }),
        DbRequest::Moves(crate::moves::Request::List { active_only: false }),
        DbRequest::Delivery(crate::delivery::Request::PendingUnits),
        DbRequest::Delivery(crate::delivery::Request::WorkUnits),
    ]
}

fn open(root: &std::path::Path) -> Result<Database> {
    let paths = Paths::resolve(&root.join("home"), std::fs::metadata(root)?.uid())?;
    let owner = paths.acquire_owner()?;
    paths.prepare_database()?;
    Database::open(
        paths,
        "host-test".into(),
        Arc::new(SystemClock),
        owner,
        DecisionLimits::default(),
    )
}

fn with_database(exercise: impl FnOnce(Database) -> Result<()>) -> Result<()> {
    let root = std::env::temp_dir().join(format!(
        "airship-memo-{}",
        crate::operations::random_hex(16)?
    ));
    std::fs::create_dir(&root)?;
    let outcome = open(&root).and_then(exercise);
    std::fs::remove_dir_all(&root)?;
    outcome
}

#[test]
fn unchanged_listings_are_answered_from_memory_until_a_commit() -> Result<()> {
    with_database(|mut database| {
        for request in listings() {
            ask(&mut database, request)?;
        }
        assert_eq!(database.read_memo.hits, 0);
        for request in listings() {
            ask(&mut database, request)?;
        }
        assert_eq!(database.read_memo.hits, 4);
        database.connection.execute(
            "UPDATE meta SET clock_floor=clock_floor+1 WHERE singleton=1",
            [],
        )?;
        for request in listings() {
            ask(&mut database, request)?;
        }
        assert_eq!(database.read_memo.hits, 4);
        Ok(())
    })
}

fn units(database: &mut Database) -> Result<Arc<crate::units::Snapshot>> {
    match ask(database, DbRequest::Units(crate::units::Request::Read))? {
        DbReply::Units(crate::units::Reply::Snapshot(snapshot)) => Ok(snapshot),
        _ => Err(Error::Closed),
    }
}

fn roots(database: &mut Database) -> Result<Vec<crate::identity::ManagedRoot>> {
    let request = crate::units::Request::VerificationRoots;
    match ask(database, DbRequest::Units(request))? {
        DbReply::Units(crate::units::Reply::VerificationRoots(roots)) => Ok(roots),
        _ => Err(Error::Closed),
    }
}

#[test]
fn units_are_read_again_only_after_a_write_that_can_change_them() -> Result<()> {
    with_database(|mut database| {
        let first = units(&mut database)?;
        assert!(roots(&mut database)?.is_empty());
        let before = database.revision();
        database.connection.execute_batch(
            "UPDATE meta SET clock_floor=clock_floor+1;
             INSERT INTO title_backfill(unit,session,runtime,path) VALUES('u','s','r','p');",
        )?;
        assert!(database.revision().all > before.all);
        assert!(Arc::ptr_eq(&first, &units(&mut database)?));

        let root = LaunchRoot {
            launch_id: "launch".into(),
            unit_id: "unit".into(),
            pid: 42,
            native_start: "ticks:1".into(),
            boot_id: "boot".into(),
            uid: 501,
            gid: 20,
            capabilities: None,
            oneshot: false,
            read_only: false,
            created_at: 0,
        };
        ask(&mut database, DbRequest::RegisterLaunchRoot(root))?;
        assert_eq!(roots(&mut database)?.len(), 1);
        let second = units(&mut database)?;
        assert!(!Arc::ptr_eq(&first, &second));

        database
            .connection
            .execute_batch("CREATE TABLE added_later(value); INSERT INTO added_later VALUES(1);")?;
        assert!(!Arc::ptr_eq(&second, &units(&mut database)?));
        Ok(())
    })
}

#[test]
fn interrupted_snapshot_recovers_without_a_unit_write() -> Result<()> {
    with_database(|mut database| {
        database.connection.progress_handler(1, Some(|| true))?;
        assert!(matches!(
            database.unit_snapshot(),
            Err(Error::Sqlite(error)) if error.sqlite_error_code() == Some(rusqlite::ErrorCode::OperationInterrupted)
        ));
        database
            .connection
            .progress_handler(0, None::<fn() -> bool>)?;
        units(&mut database)?;
        Ok(())
    })
}

#[test]
fn refused_snapshots_are_read_once_per_unit_revision() -> Result<()> {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    with_database(|mut database| {
        let DbReply::Status(status) = ask(&mut database, DbRequest::ReadStatus)? else {
            return Err(Error::Closed);
        };
        let mut begin = crate::units::store::tests::begin_request("fixture")?;
        begin.generation = status.cursor.generation;
        begin.key = crate::operations::RequestKey::generate(status.clock_floor)?;
        let request = crate::units::Request::Begin(Box::new(begin));
        ask(&mut database, DbRequest::Units(request))?;
        database.connection.execute_batch(
            "WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n<10000)
             INSERT INTO launch_roots SELECT n,id,42,'ticks:7','fixture',1000,1000,'[null,false,false]',1 FROM ids CROSS JOIN units;
             INSERT INTO unit_launches(id,operation_id,unit_id,phase,root_launch,created_at)
             SELECT r.launch_id,u.operation_id,u.id,'released',r.launch_id,1
             FROM launch_roots r JOIN units u ON u.id=r.unit_id",
        )?;
        let reads = Arc::new(AtomicUsize::new(0));
        let count = reads.clone();
        database
            .connection
            .authorizer(Some(move |context: AuthContext<'_>| {
                if let AuthAction::Read {
                    table_name: "launch_roots",
                    column_name: "restrictions",
                    ..
                } = context.action
                {
                    count.fetch_add(1, Ordering::Relaxed);
                }
                Authorization::Allow
            }))?;
        for revision in 1..=2 {
            assert!(matches!(units(&mut database), Err(Error::StoreBusy)));
            database
                .connection
                .execute_batch("UPDATE meta SET clock_floor=clock_floor+1")?;
            assert!(matches!(
                ask(&mut database, DbRequest::UnitsAudit),
                Err(Error::StoreBusy)
            ));
            assert!(matches!(units(&mut database), Err(Error::StoreBusy)));
            assert_eq!(reads.load(Ordering::Relaxed), revision);
            database
                .connection
                .execute_batch("UPDATE launch_roots SET pid=pid+1 WHERE launch_id='1'")?;
        }
        database
            .connection
            .execute_batch("UPDATE units SET phase='closed',closed=started")?;
        assert!(units(&mut database)?.launches.is_empty());
        assert_eq!(reads.load(Ordering::Relaxed), 3);
        database.connection.execute_batch(
            "INSERT INTO units VALUES('u','u','host','{','l',NULL,NULL,'stopped',NULL,1,1,NULL,'op')",
        )?;
        assert!(units(&mut database).is_err());
        assert!(ask(&mut database, DbRequest::UnitsAudit).is_err());
        assert_eq!(reads.load(Ordering::Relaxed), 4);
        Ok(())
    })
}

#[test]
fn launch_roots_beyond_the_earlier_size_limit_still_register_and_load() -> Result<()> {
    with_database(|mut database| {
        let capabilities: std::collections::BTreeSet<String> =
            (0..64).map(|index| format!("{index:0>128}")).collect();
        for index in 0..140 {
            let root = LaunchRoot {
                launch_id: format!("launch-{index}"),
                unit_id: "unit".into(),
                pid: 42,
                native_start: "ticks:1".into(),
                boot_id: "boot".into(),
                uid: 501,
                gid: 20,
                capabilities: Some(capabilities.clone()),
                oneshot: false,
                read_only: false,
                created_at: 0,
            };
            ask(&mut database, DbRequest::RegisterLaunchRoot(root))?;
        }
        assert_eq!(load_launch_roots(&database.connection)?.len(), 140);
        Ok(())
    })
}

#[test]
fn unit_and_authority_reads_never_use_a_table_the_unit_revision_ignores() -> Result<()> {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    with_database(|mut database| {
        let spec = serde_json::json!({"role":"agent","runtime":"fixture","cwd":"/fixture","tier":null,"weight":null,"model":null,"effort":null,"permissions":"ask","framework":"none","parent":null,"tags":{},"capabilities":[],"oneshot":false,"launch":{"unit":"fixture","cwd":"/fixture","unit_dir":"/fixture/unit","mode":"tui","model":null,"effort":null,"permission":"ask","allow":[],"brief":null,"prompt":null,"session_id":null,"resume_id":null,"skills_dir":null,"extra_dirs":[],"env":{}}});
        database.connection.execute(
            "INSERT INTO units VALUES('unit','fixture','host',?1,'launch',NULL,NULL,'stopped',NULL,1,1,NULL,'operation')",
            [spec.to_string()],
        )?;
        let read = Arc::new(Mutex::new(std::collections::BTreeSet::new()));
        let tables = read.clone();
        database
            .connection
            .authorizer(Some(move |context: AuthContext<'_>| {
                if let AuthAction::Read { table_name, .. } = context.action
                    && let Ok(mut tables) = tables.lock()
                {
                    tables.insert(table_name.to_owned());
                }
                Authorization::Allow
            }))?;
        let snapshot = database.unit_snapshot()?;
        database.units_read(crate::units::Request::VerificationRoots, 1)?;
        assert!(crate::units::audit::eligible(
            &mut database.connection,
            &snapshot,
            1
        )?);
        crate::moves::store::apply(
            &mut database.connection,
            crate::moves::Request::List { active_only: true },
            1,
        )?;
        let read = read.lock().map_err(|_| Error::Closed)?;
        for table in [
            "units",
            "runner_steps",
            "move_records",
            "unit_session_state",
        ] {
            assert!(read.contains(table), "{table} was not read");
        }
        for table in revision::OUTSIDE_UNITS {
            assert!(!read.contains(table), "{table} is read with units");
        }
        Ok(())
    })
}

#[test]
fn existing_launch_and_stop_starts_match_by_value_before_and_after_indexing() -> Result<()> {
    with_database(|database| {
        let uid = std::fs::metadata(database.paths.home())?.uid();
        let paths = Paths::resolve(&database.paths.home().join("legacy"), uid)?;
        let db = Connection::open(paths.database())?;
        db.execute_batch(SCHEMA)?;
        db.execute_batch(
            "CREATE TABLE units(id TEXT PRIMARY KEY,name TEXT,closed INTEGER);
             CREATE TABLE unit_stop_evidence(launch TEXT PRIMARY KEY,payload TEXT);
             INSERT INTO units VALUES('unit','unit',1);",
        )?;
        let keys = |pid, start: &str| ProcessKeys(vec![(pid, "boot".into(), Some(start.into()))]);
        let cases = [("ticks:0002", "ticks:2"), ("time:+0002:00003", "time:2:3")];
        for (saved, start) in cases {
            db.execute("INSERT INTO launch_roots VALUES(?1,'unit',42,?1,'boot',501,20,'[null,false,false]',1)", [saved])?;
            let mut root = read_peer_roots(paths.home(), uid, &keys(42, start))?
                .pop()
                .ok_or(Error::Closed)?;
            root.pid = 43;
            let members = serde_json::json!([{"root":root,"parent":42,"group":1,"session":1}]);
            db.execute(
                "INSERT INTO unit_stop_evidence VALUES(?1,?2)",
                params![saved, members.to_string()],
            )?;
        }
        for _ in 0..2 {
            db.execute_batch(crate::units::store::SCHEMA)?;
            for (_, start) in cases {
                assert!(keys(42, start).closed_launch(&db)?);
                assert!(keys(43, start).closed_launch(&db)?);
                assert_eq!(
                    read_peer_roots(paths.home(), uid, &keys(42, start))?.len(),
                    1
                );
            }
            assert!(!keys(42, "ticks:3").closed_launch(&db)?);
            assert!(!keys(43, "time:2:4").closed_launch(&db)?);
        }
        Ok(())
    })
}
