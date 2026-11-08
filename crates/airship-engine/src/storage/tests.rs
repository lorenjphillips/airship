use super::*;
use crate::operations::{InspectionScope, RequestKey};
use std::future::Future;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::PathBuf;
use std::sync::Barrier;
use std::sync::atomic::{AtomicU64, Ordering};

type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

struct Fixture {
    root: PathBuf,
    paths: Paths,
    clock: Arc<TestClock>,
}
struct TestClock(AtomicU64);
impl Clock for TestClock {
    fn now(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}
impl TestClock {
    fn set(&self, now: u64) {
        self.0.store(now, Ordering::SeqCst);
    }
}

impl Fixture {
    fn new() -> Result<Self> {
        let root = std::env::temp_dir().join(format!("airship-storage-{}", random_hex(16)?));
        std::fs::create_dir(&root)?;
        let uid = std::fs::metadata(&root)?.uid();
        let paths = Paths::resolve(&root.join("home"), uid)?;
        Ok(Self {
            root,
            paths,
            clock: Arc::new(TestClock(AtomicU64::new(1800000000))),
        })
    }
    fn database(&self) -> Result<Database> {
        let owner = self.paths.acquire_owner()?;
        self.paths.prepare_database()?;
        Database::open(
            self.paths.clone(),
            "host-test".into(),
            self.clock.clone(),
            owner,
            DecisionLimits::default(),
        )
    }
    fn writer(&self) -> Result<Writer> {
        Writer::open(
            self.paths.clone(),
            "host-test".into(),
            self.clock.clone(),
            DecisionLimits::default(),
        )
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn authorization() -> Authorization {
    Authorization {
        principal_key: "external:host-test:process-test".into(),
        asker_key: "label:sample".into(),
        policy_revision: 0,
        inspect: InspectionScope::External,
    }
}
fn request(generation: &str, now: u64) -> Result<CreateDecision> {
    Ok(CreateDecision {
        authorization: authorization(),
        generation: generation.into(),
        key: RequestKey::generate(now)?,
        expected_policy_revision: 0,
        input: DecisionInput {
            action: None,
            asker: Asker::External {
                label: "sample".into(),
                caller_host: "host-test".into(),
                via_unit: None,
            },
            question: "Preserve this question?\n".into(),
            recommendation: "Keep every byte.  \n".into(),
            options: vec!["Yes\n".into()],
            context: "context\n".into(),
        },
    })
}
fn run<F: Future>(future: F) -> std::result::Result<F::Output, Box<dyn std::error::Error>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()?;
    Ok(runtime.block_on(async { tokio::time::timeout(Duration::from_secs(10), future).await })?)
}
fn decision_event(
    subscription: &mut Subscription,
) -> std::result::Result<Arc<Event>, Box<dyn std::error::Error>> {
    let Some(Frame::Event(notification)) = run(subscription.next())? else {
        return Err("missing notification event".into());
    };
    assert_eq!(notification.kind, "notification.created");
    let Some(Frame::Event(decision)) = run(subscription.next())? else {
        return Err("missing decision event".into());
    };
    assert_eq!(decision.kind, "decision.created");
    assert_eq!(decision.cursor.seq, notification.cursor.seq + 1);
    let payload: serde_json::Value = serde_json::from_str(&notification.payload)?;
    assert_eq!(payload["seq"], notification.revision);
    assert!(payload.get("body").is_none());
    assert!(payload.get("data").is_none());
    Ok(decision)
}

fn status(writer: &Writer) -> std::result::Result<Status, Box<dyn std::error::Error>> {
    match run(writer.submit(DbRequest::ReadStatus))?? {
        DbReply::Status(status) => Ok(status),
        _ => Err("unexpected reply".into()),
    }
}
fn committed(
    writer: &Writer,
    request: CreateDecision,
) -> std::result::Result<CommitReceipt, Box<dyn std::error::Error>> {
    match run(writer.submit(DbRequest::CreateDecision(request)))?? {
        DbReply::Committed(receipt) => Ok(*receipt),
        _ => Err("unexpected reply".into()),
    }
}
fn subscription(
    writer: &Writer,
    cursor: Option<Cursor>,
) -> std::result::Result<Subscription, Box<dyn std::error::Error>> {
    match run(writer.submit(DbRequest::SnapshotAndSubscribe {
        authorization: authorization(),
        cursor,
    }))?? {
        DbReply::Subscription(subscription) => Ok(subscription),
        _ => Err("unexpected reply".into()),
    }
}

#[test]
fn idle_delivery_requests_preserve_the_live_subscription() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let mut live = subscription(&writer, None)?;
    loop {
        if matches!(run(live.next())?, Some(Frame::SnapshotEnd(_))) {
            break;
        }
    }
    for _ in 0..16 {
        assert!(matches!(
            run(
                writer.submit(DbRequest::Delivery(crate::delivery::Request::Arm(
                    "absent-operation".into()
                )))
            )??,
            DbReply::Delivery(crate::delivery::Reply::Updated(false))
        ));
    }
    let generation = status(&writer)?.cursor.generation;
    committed(&writer, request(&generation, fixture.clock.now())?)?;
    assert!(matches!(run(live.next())?, Some(Frame::Event(_))));
    Ok(())
}

#[test]
fn canonical_home_owner_race_and_stable_lock() -> TestResult {
    let fixture = Fixture::new()?;
    symlink(fixture.paths.home(), fixture.root.join("alias"))?;
    let alias = Paths::resolve(
        &fixture.root.join("alias"),
        std::fs::metadata(&fixture.root)?.uid(),
    )?;
    assert_eq!(alias.home(), fixture.paths.home());
    let barrier = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let threads: Vec<_> = [fixture.paths.clone(), alias]
        .into_iter()
        .map(|paths| {
            let barrier = barrier.clone();
            let release = release.clone();
            thread::spawn(move || {
                barrier.wait();
                let lock = paths.acquire_owner();
                let won = lock.is_ok();
                release.wait();
                drop(lock);
                won
            })
        })
        .collect();
    let mut winners = 0;
    for thread in threads {
        if thread.join().map_err(|_| "owner test thread failed")? {
            winners += 1;
        }
    }
    assert_eq!(winners, 1);
    let path = fixture.paths.home().join("run/owner.lock");
    let inode = std::fs::metadata(&path)?.ino();
    let lock = fixture.paths.acquire_owner()?;
    assert!(matches!(
        fixture.paths.acquire_owner(),
        Err(crate::paths::Error::OwnerBusy)
    ));
    drop(lock);
    assert_eq!(std::fs::metadata(path)?.ino(), inode);
    Ok(())
}

#[test]
fn paths_reject_symlinked_state_and_foreign_owner() -> TestResult {
    let fixture = Fixture::new()?;
    let uid = std::fs::metadata(&fixture.root)?.uid();
    assert!(matches!(
        Paths::resolve(fixture.paths.home(), uid.saturating_add(1)),
        Err(crate::paths::Error::InvalidPath)
    ));
    std::fs::remove_dir(fixture.paths.home().join("state"))?;
    std::fs::create_dir(fixture.root.join("elsewhere"))?;
    symlink(
        fixture.root.join("elsewhere"),
        fixture.paths.home().join("state"),
    )?;
    assert!(matches!(
        Paths::resolve(fixture.paths.home(), uid),
        Err(crate::paths::Error::InvalidPath)
    ));
    Ok(())
}

#[test]
fn sqlite_identity_pragmas_and_private_modes() -> TestResult {
    let fixture = Fixture::new()?;
    let database = fixture.database()?;
    let (version, source): (String, String) =
        database
            .connection
            .query_row("SELECT sqlite_version(),sqlite_source_id()", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?;
    assert_eq!(version, "3.54.1");
    assert_eq!(
        source,
        "2026-10-16 14:45:20 555e07ef33f69a0957d24d8e555b702464a131d6f1607f4c3c1e4551e8e6ca76"
    );
    for (pragma, expected) in [
        ("synchronous", 2),
        ("foreign_keys", 1),
        ("trusted_schema", 0),
        ("busy_timeout", 250),
        ("mmap_size", 0),
        ("cache_size", -8192),
        ("wal_autocheckpoint", 0),
    ] {
        let value: i64 = database
            .connection
            .query_row(&format!("PRAGMA {pragma}"), [], |row| row.get(0))?;
        assert_eq!(value, expected, "{pragma}");
    }
    let journal: String = database
        .connection
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
    assert_eq!(journal, "wal");
    #[cfg(target_os = "macos")]
    assert_eq!(
        database
            .connection
            .query_row("PRAGMA fullfsync", [], |row| row.get::<_, i64>(0))?,
        1
    );
    for path in [
        fixture.paths.home().to_owned(),
        fixture.paths.home().join("run"),
        fixture.paths.home().join("state"),
    ] {
        assert_eq!(std::fs::metadata(path)?.permissions().mode() & 0o777, 0o700);
    }
    for path in [
        fixture.paths.database(),
        fixture.paths.wal(),
        fixture.paths.home().join("state/control.sqlite3-shm"),
        fixture.paths.home().join("run/owner.lock"),
    ] {
        assert_eq!(std::fs::metadata(path)?.permissions().mode() & 0o777, 0o600);
    }
    Ok(())
}

#[test]
fn migration_and_service_bootstrap_have_identical_complete_schemas() -> TestResult {
    let service = Fixture::new()?;
    let database = service.database()?;
    let migration = Fixture::new()?;
    let owner = migration.paths.acquire_owner()?;
    let generation = random_hex(16)?;
    migration_create(&migration.paths, &owner, "host-test", &generation, 1)?;
    let staged = Connection::open_with_flags(
        migration
            .paths
            .home()
            .join(format!("state/migration-{generation}.sqlite3")),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let schema = |connection: &Connection| -> Result<Vec<(String, String, String)>> {
        let mut statement = connection.prepare(
            "SELECT type,name,sql FROM sqlite_schema WHERE sql IS NOT NULL ORDER BY type,name",
        )?;
        Ok(statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?)
    };
    assert_eq!(schema(&database.connection)?, schema(&staged)?);
    let selected: (String, String, bool) = staged.query_row(
        "SELECT host_identity,generation,rust_accepted FROM meta WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    assert_eq!(selected, ("host-test".into(), generation, false));
    Ok(())
}

#[test]
fn same_key_is_one_decision_event_and_result_and_conflicts() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let generation = status(&writer)?.cursor.generation;
    let request = request(&generation, fixture.clock.now())?;
    let first = committed(&writer, request.clone())?;
    let retry = committed(&writer, request.clone())?;
    assert_eq!(first, retry);
    assert_eq!(first.result.input, request.input);
    let status = status(&writer)?;
    assert_eq!(status.cursor.seq, 2);
    assert_eq!(status.decisions.len(), 1);
    let mut changed = request.clone();
    changed.input.context.push('!');
    assert!(matches!(
        run(writer.submit(DbRequest::CreateDecision(changed)))?,
        Err(Error::IdempotencyConflict(_))
    ));
    let mut changed = request.clone();
    changed.authorization.principal_key = "external:host-test:other-process".into();
    assert!(matches!(
        run(writer.submit(DbRequest::CreateDecision(changed)))?,
        Err(Error::IdempotencyConflict(_))
    ));
    let mut changed = request;
    changed.key.issued_at += 1;
    assert!(matches!(
        run(writer.submit(DbRequest::CreateDecision(changed)))?,
        Err(Error::IdempotencyConflict(_))
    ));
    Ok(())
}

#[test]
fn committed_but_unpublished_reopens_and_replays_once() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    let before = cursor(&database.connection)?.0;
    let request = request(&before.generation, fixture.clock.now())?;
    database.fault = Fault::DropPublish;
    assert!(matches!(
        database.create_decision(request.clone()),
        Err(Error::Closed)
    ));
    drop(database);
    let writer = fixture.writer()?;
    let receipt = committed(&writer, request)?;
    assert_eq!(receipt.cursor.seq, 2);
    let mut subscription = subscription(&writer, Some(before))?;
    assert_eq!(decision_event(&mut subscription)?.cursor, receipt.cursor);
    assert!(matches!(run(subscription.next())?,Some(Frame::CaughtUp(cursor)) if cursor.seq == 2));
    assert_eq!(status(&writer)?.decisions.len(), 1);
    Ok(())
}

#[test]
fn commit_rejection_rolls_back_without_event_or_acknowledgement() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    let generation = cursor(&database.connection)?.0.generation;
    database.connection.commit_hook(Some(|| true))?;
    let request = request(&generation, fixture.clock.now())?;
    assert!(matches!(
        database.create_decision(request.clone()),
        Err(Error::Sqlite(_))
    ));
    database.connection.commit_hook(None::<fn() -> bool>)?;
    for table in ["events", "decisions", "operations"] {
        let count: i64 =
            database
                .connection
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                    row.get(0)
                })?;
        assert_eq!(count, 0);
    }
    assert_eq!(database.create_decision(request)?.cursor.seq, 2);
    Ok(())
}

#[test]
fn sqlite_full_rolls_back_all_rows() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    let generation = cursor(&database.connection)?.0.generation;
    let pages: i64 = database
        .connection
        .query_row("PRAGMA page_count", [], |row| row.get(0))?;
    database
        .connection
        .execute_batch(&format!("PRAGMA max_page_count={pages}"))?;
    let mut request = request(&generation, fixture.clock.now())?;
    request.input.recommendation = "界".repeat(600);
    request.input.options = vec!["界".repeat(200); 6];
    request.input.context = "界".repeat(400);
    let error = database
        .create_decision(request)
        .err()
        .ok_or("expected full error")?;
    assert!(
        matches!(error,Error::Sqlite(rusqlite::Error::SqliteFailure(error,_)) if error.code == rusqlite::ErrorCode::DiskFull)
    );
    assert_eq!(cursor(&database.connection)?.0.seq, 0);
    assert_eq!(
        database
            .connection
            .query_row("SELECT count(*) FROM decisions", [], |row| row
                .get::<_, i64>(0))?,
        0
    );
    assert_eq!(
        database
            .connection
            .query_row("SELECT count(*) FROM operations", [], |row| row
                .get::<_, i64>(0))?,
        0
    );
    Ok(())
}

#[test]
fn clock_rollback_after_pruning_never_reexecutes_key() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    let generation = cursor(&database.connection)?.0.generation;
    let request = request(&generation, fixture.clock.now())?;
    database.create_decision(request.clone())?;
    let later = fixture.clock.now() + 9 * 86400;
    fixture.clock.set(later);
    database.maintain()?;
    assert_eq!(
        database
            .connection
            .query_row("SELECT count(*) FROM operations", [], |row| row
                .get::<_, i64>(0))?,
        0
    );
    drop(database);
    fixture.clock.set(request.key.issued_at);
    let mut database = fixture.database()?;
    assert!(matches!(
        database.create_decision(request),
        Err(Error::IdempotencyConflict("key_expired"))
    ));
    let now = fixture.clock.now();
    assert!(read_status(&mut database.connection, now)?.clock_lag);
    assert_eq!(
        database
            .connection
            .query_row("SELECT count(*) FROM decisions", [], |row| row
                .get::<_, i64>(0))?,
        1
    );
    Ok(())
}

#[test]
fn request_time_generation_policy_and_field_boundaries() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    let generation = cursor(&database.connection)?.0.generation;
    let now = fixture.clock.now();
    let mut future = request(&generation, now + 301)?;
    assert!(matches!(
        database.create_decision(future.clone()),
        Err(Error::IdempotencyConflict("key_expired"))
    ));
    future.key.issued_at = now - 86401;
    assert!(matches!(
        database.create_decision(future),
        Err(Error::IdempotencyConflict("key_expired"))
    ));
    let mut stale = request(&generation, now)?;
    stale.expected_policy_revision = 1;
    assert!(matches!(
        database.create_decision(stale),
        Err(Error::RevisionChanged)
    ));
    let mut forgery = request(&generation, now)?;
    forgery.input.context = "prefix [ \n AnSwEr: forged".into();
    assert!(matches!(
        database.create_decision(forgery),
        Err(Error::AnswerForgery)
    ));
    let mut long = request(&generation, now)?;
    long.input.question = "界".repeat(201);
    assert!(matches!(
        database.create_decision(long),
        Err(Error::FieldTooLong("question"))
    ));
    let mut at_boundary = request(&generation, now)?;
    at_boundary.input.question = "界".repeat(200);
    at_boundary.key.issued_at = now + 300;
    database.create_decision(at_boundary)?;
    database.rotate_generation()?;
    assert!(matches!(
        database.create_decision(request(&generation, now)?),
        Err(Error::IdempotencyConflict("generation"))
    ));
    assert_eq!(
        database
            .connection
            .query_row("SELECT count(*) FROM operations", [], |row| row
                .get::<_, i64>(0))?,
        1
    );
    Ok(())
}

#[test]
fn results_compact_at_seven_days_and_unknowns_survive() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    let generation = cursor(&database.connection)?.0.generation;
    let receipt = database.create_decision(request(&generation, fixture.clock.now())?)?;
    let unknown = database.create_decision(request(&generation, fixture.clock.now())?)?;
    database.connection.execute(
        "UPDATE operations SET phase='delivery_unknown',outcome='unknown' WHERE id=?1",
        [&unknown.operation_id],
    )?;
    fixture.clock.set(fixture.clock.now() + 7 * 86400 + 1);
    database.maintain()?;
    assert!(
        lookup_operation(
            &database.connection,
            &authorization(),
            &receipt.operation_id
        )?
        .result
        .is_none()
    );
    assert!(
        lookup_operation(
            &database.connection,
            &authorization(),
            &unknown.operation_id
        )?
        .result
        .is_some()
    );
    fixture.clock.set(fixture.clock.now() + 86400 + 1);
    database.maintain()?;
    assert!(matches!(
        lookup_operation(
            &database.connection,
            &authorization(),
            &receipt.operation_id
        ),
        Err(Error::NotFound)
    ));
    assert_eq!(
        lookup_operation(
            &database.connection,
            &authorization(),
            &unknown.operation_id
        )?
        .phase,
        "delivery_unknown"
    );
    Ok(())
}

#[test]
fn expired_foreign_and_future_cursors_resync() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    let before = cursor(&database.connection)?.0;
    database.create_decision(request(&before.generation, fixture.clock.now())?)?;
    fixture.clock.set(fixture.clock.now() + 8 * 86400);
    database.maintain()?;
    drop(database);
    let writer = fixture.writer()?;
    for cursor in [
        before.clone(),
        Cursor {
            generation: "different".into(),
            seq: 1,
        },
        Cursor {
            generation: before.generation,
            seq: 100,
        },
    ] {
        let mut subscription = subscription(&writer, Some(cursor))?;
        assert!(matches!(
            run(subscription.next())?,
            Some(Frame::ResyncRequired)
        ));
        assert!(run(subscription.next())?.is_none());
    }
    Ok(())
}

#[test]
fn operation_inspection_does_not_grant_cross_principal_access() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    let generation = cursor(&database.connection)?.0.generation;
    let external = database.create_decision(request(&generation, fixture.clock.now())?)?;
    let mut unit_request = request(&generation, fixture.clock.now())?;
    unit_request.authorization.principal_key = "unit:unit-a:launch-a".into();
    let unit = database.create_decision(unit_request)?;
    assert!(matches!(
        lookup_operation(&database.connection, &authorization(), &unit.operation_id),
        Err(Error::Refused)
    ));
    let mut auth = authorization();
    auth.inspect = InspectionScope::Unit("unit-a".into());
    assert!(lookup_operation(&database.connection, &auth, &unit.operation_id).is_ok());
    assert!(matches!(
        lookup_operation(&database.connection, &auth, &external.operation_id),
        Err(Error::Refused)
    ));
    auth.inspect = InspectionScope::Unit("unit-b".into());
    assert!(matches!(
        lookup_operation(&database.connection, &auth, &unit.operation_id),
        Err(Error::Refused)
    ));
    auth.inspect = InspectionScope::Operator;
    assert!(lookup_operation(&database.connection, &auth, &unit.operation_id).is_ok());
    Ok(())
}

#[test]
fn snapshot_and_replay_merge_with_commits_without_gaps() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let start = status(&writer)?.cursor;
    let first = committed(&writer, request(&start.generation, fixture.clock.now())?)?;
    let mut snapshot = subscription(&writer, None)?;
    let second = committed(&writer, request(&start.generation, fixture.clock.now())?)?;
    let mut snapshot_ids = Vec::new();
    loop {
        match run(snapshot.next())?.ok_or("snapshot ended")? {
            Frame::SnapshotBegin(cursor) => assert_eq!(cursor.seq, first.cursor.seq),
            Frame::SnapshotChunk(decisions) => {
                snapshot_ids.extend(decisions.into_iter().map(|decision| decision.id))
            }
            Frame::SnapshotEnd(cursor) => {
                assert_eq!(cursor.seq, first.cursor.seq);
                break;
            }
            _ => return Err("unexpected snapshot frame".into()),
        }
    }
    assert_eq!(snapshot_ids, vec![first.result.id]);
    for request in [
        crate::notifications::Request::Read { after: 0 },
        crate::notifications::Request::Claim,
        crate::notifications::Request::AppSeen,
    ] {
        run(writer.submit(DbRequest::Notifications(request)))??;
    }
    run(writer.submit(DbRequest::Units(crate::units::Request::ExpireAccepted)))??;
    assert_eq!(decision_event(&mut snapshot)?.cursor, second.cursor);
    let mut replay = subscription(&writer, Some(start.clone()))?;
    let third = committed(&writer, request(&start.generation, fixture.clock.now())?)?;
    let mut seqs = Vec::new();
    while seqs.len() < 6 {
        match run(replay.next())?.ok_or("replay ended")? {
            Frame::Event(event) => seqs.push(event.cursor.seq),
            Frame::CaughtUp(cursor) => assert_eq!(cursor.seq, second.cursor.seq),
            _ => return Err("unexpected replay frame".into()),
        }
    }
    assert_eq!(
        seqs,
        vec![
            first.cursor.seq - 1,
            first.cursor.seq,
            second.cursor.seq - 1,
            second.cursor.seq,
            third.cursor.seq - 1,
            third.cursor.seq
        ]
    );
    Ok(())
}

#[test]
fn subscriber_overflow_is_local_and_producer_keeps_progressing() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    let before = cursor(&database.connection)?.0;
    let global = Arc::new(AtomicUsize::new(0));
    let initial = Arc::new(AtomicUsize::new(0));
    let mut slow = Subscription::new("external:test".into(), 0, global.clone(), initial.clone());
    let mut healthy = Subscription::new("external:test".into(), 0, global.clone(), initial);
    database.subscribers = vec![slow.weak(), healthy.weak()];
    for index in 1..=300 {
        let receipt =
            database.create_decision(request(&before.generation, fixture.clock.now())?)?;
        database
            .connection
            .execute("UPDATE decisions SET status='answered'", [])?;
        assert_eq!(receipt.cursor.seq, index * 2);
        assert_eq!(decision_event(&mut healthy)?.cursor, receipt.cursor);
    }
    assert!(matches!(run(slow.next())?, Some(Frame::ResyncRequired)));
    assert_eq!(global.load(Ordering::Relaxed), 0);
    Ok(())
}

#[test]
fn every_snapshot_and_replay_seam_converges() -> TestResult {
    for replay in [false, true] {
        for target in [
            SnapshotSeam::BeforePin,
            SnapshotSeam::AfterPin,
            SnapshotSeam::Registered,
            SnapshotSeam::Materialized,
            SnapshotSeam::Released,
        ] {
            let fixture = Fixture::new()?;
            let mut database = fixture.database()?;
            let before = cursor(&database.connection)?.0;
            database.create_decision(request(&before.generation, fixture.clock.now())?)?;
            let (at_tx, at_rx) = mpsc::sync_channel(1);
            let (resume_tx, resume_rx) = mpsc::sync_channel(1);
            let resume_rx = std::sync::Mutex::new(resume_rx);
            let hook = Arc::new(move |seam| {
                if seam == target {
                    let _ = at_tx.send(());
                    if let Ok(receiver) = resume_rx.lock() {
                        let _ = receiver.recv_timeout(Duration::from_secs(5));
                    }
                }
            });
            let (pin_tx, pin_rx) = mpsc::sync_channel(1);
            let (registered_tx, registered_rx) = mpsc::sync_channel(1);
            let (reply_tx, reply_rx) = oneshot::channel();
            database.readers[0].submit(ReadJob::Subscribe {
                request: SnapshotRequest {
                    cursor: replay.then_some(before.clone()),
                    principal: authorization().principal_key,
                    global_bytes: database.global_bytes.clone(),
                    materialization: database.materialization.clone(),
                    initial_bytes: database.initial_bytes.clone(),
                    seam: Some(hook),
                },
                pinned: pin_tx,
                registered: registered_rx,
                reply: Reply(reply_tx),
            });
            let receipt;
            if target == SnapshotSeam::BeforePin {
                at_rx.recv_timeout(Duration::from_secs(5))?;
                receipt =
                    database.create_decision(request(&before.generation, fixture.clock.now())?)?;
                resume_tx.send(())?;
                let (_, subscriber) = pin_rx.recv_timeout(Duration::from_secs(5))??;
                database.subscribers.push(subscriber);
                registered_tx.send(())?;
            } else {
                let (_, subscriber) = pin_rx.recv_timeout(Duration::from_secs(5))??;
                database.subscribers.push(subscriber);
                registered_tx.send(())?;
                at_rx.recv_timeout(Duration::from_secs(5))?;
                receipt =
                    database.create_decision(request(&before.generation, fixture.clock.now())?)?;
                resume_tx.send(())?;
            }
            let mut subscription = match run(reply_rx)??.result? {
                DbReply::Subscription(subscription) => subscription,
                _ => return Err("unexpected seam reply".into()),
            };
            let third =
                database.create_decision(request(&before.generation, fixture.clock.now())?)?;
            let mut seen = std::collections::BTreeSet::new();
            let mut notified = std::collections::BTreeSet::new();
            loop {
                match run(subscription.next())?.ok_or("missing seam event")? {
                    Frame::SnapshotChunk(decisions) => {
                        for decision in decisions {
                            assert!(seen.insert(decision.id));
                        }
                    }
                    Frame::Event(event) if event.kind == "notification.created" => {
                        assert!(notified.insert(event.cursor.seq));
                    }
                    Frame::Event(event) => {
                        assert_eq!(event.kind, "decision.created");
                        assert!(notified.contains(&(event.cursor.seq - 1)));
                        assert!(seen.insert(event.entity_id.clone()));
                        if event.cursor == third.cursor {
                            break;
                        }
                    }
                    Frame::SnapshotBegin(_) | Frame::SnapshotEnd(_) | Frame::CaughtUp(_) => (),
                    _ => return Err("unexpected seam frame".into()),
                }
            }
            assert_eq!(seen.len(), 3);
            assert!(notified.contains(&(third.cursor.seq - 1)));
            assert!(seen.contains(&receipt.result.id));
            assert!(seen.contains(&third.result.id));
        }
    }
    Ok(())
}

fn seed_operations(
    database: &Database,
    generation: &str,
    count: i64,
    phase: &str,
    outcome: &str,
) -> Result<()> {
    database.connection.execute("WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<?1) INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,kind,phase,outcome,revision,result,created_at,updated_at,policy_revision) SELECT ?2,'op-seed-'||x,'seed-'||x,0,'external:fixture','hash','ask',?3,?4,1,'result',0,0,0 FROM n",params![count,generation,phase,outcome])?;
    Ok(())
}

#[test]
fn operation_capacity_reserves_inspection_and_nonterminal_admission() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    let generation = cursor(&database.connection)?.0.generation;
    seed_operations(&database, &generation, 180000, "succeeded", "confirmed")?;
    assert!(matches!(
        database.create_decision(request(&generation, fixture.clock.now())?),
        Err(Error::StoreBusy)
    ));
    assert!(lookup_operation(&database.connection, &authorization(), "op-seed-1").is_ok());
    database.connection.execute(
        "DELETE FROM operations WHERE CAST(substr(id,9) AS INTEGER)>1024",
        [],
    )?;
    database.connection.execute(
        "UPDATE operations SET phase='running',outcome='not_attempted'",
        [],
    )?;
    assert!(matches!(
        database.create_decision(request(&generation, fixture.clock.now())?),
        Err(Error::StoreBusy)
    ));
    database.maintain()?;
    assert_eq!(
        database
            .connection
            .query_row("SELECT count(*) FROM operations", [], |row| row
                .get::<_, i64>(0))?,
        1024
    );
    Ok(())
}

#[test]
fn event_count_retention_prunes_in_bounded_transactions() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    database.connection.execute("WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x<101005) INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) SELECT 'transaction','test','entity',1,'public','{}',?1 FROM n",[db(fixture.clock.now())?])?;
    database.maintain()?;
    let (count, oldest): (i64, i64) =
        database
            .connection
            .query_row("SELECT count(*),min(seq) FROM events", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?;
    assert_eq!(count, 100000);
    assert_eq!(oldest, 1006);
    assert_eq!(cursor(&database.connection)?.1, 1006);
    assert_eq!(cursor(&database.connection)?.0.seq, 101005);
    Ok(())
}

#[test]
fn retention_keeps_terminal_operations_that_rows_still_reference() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    let generation = cursor(&database.connection)?.0.generation;
    fixture.clock.set(8 * 86400 + 1);
    seed_operations(&database, &generation, 3, "succeeded", "confirmed")?;
    database
        .connection
        .execute("UPDATE meta SET clock_floor=0", [])?;
    database.connection.execute(
        "INSERT INTO unit_session_intents(operation,unit,revision,action) VALUES('op-seed-1','unit-fixture',1,'close')",
        [],
    )?;
    database.connection.execute(
        "INSERT INTO config_permission_intents(operation,content) VALUES('op-seed-2','{}')",
        [],
    )?;
    database.maintain()?;
    let remaining = database
        .connection
        .prepare("SELECT id FROM operations ORDER BY id")?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    assert_eq!(remaining, ["op-seed-1", "op-seed-2"]);
    database
        .connection
        .execute("DELETE FROM unit_session_intents", [])?;
    database.maintain()?;
    let count: i64 =
        database
            .connection
            .query_row("SELECT count(*) FROM operations", [], |row| row.get(0))?;
    assert_eq!(count, 1);
    Ok(())
}

#[test]
fn compaction_processes_more_than_one_thousand_results() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    let generation = cursor(&database.connection)?.0.generation;
    fixture.clock.set(7 * 86400 + 1);
    seed_operations(&database, &generation, 2005, "succeeded", "confirmed")?;
    database
        .connection
        .execute("UPDATE meta SET clock_floor=0", [])?;
    database.maintain()?;
    assert_eq!(
        database.connection.query_row(
            "SELECT count(*) FROM operations WHERE result IS NOT NULL",
            [],
            |row| row.get::<_, i64>(0)
        )?,
        0
    );
    assert_eq!(
        database
            .connection
            .query_row("SELECT count(*) FROM operations", [], |row| row
                .get::<_, i64>(0))?,
        2005
    );
    Ok(())
}

#[test]
fn configured_decision_caps_reject_before_any_rows_change() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    database.limits = DecisionLimits {
        max_open: 1,
        max_open_external: 1,
    };
    let generation = cursor(&database.connection)?.0.generation;
    database.create_decision(request(&generation, fixture.clock.now())?)?;
    assert!(matches!(
        database.create_decision(request(&generation, fixture.clock.now())?),
        Err(Error::AskCap)
    ));
    let mut other = request(&generation, fixture.clock.now())?;
    other.authorization.asker_key = "label:other".into();
    other.input.asker = Asker::External {
        label: "other".into(),
        caller_host: "host-test".into(),
        via_unit: None,
    };
    assert!(matches!(
        database.create_decision(other),
        Err(Error::AskCapHost)
    ));
    for (table, expected) in [
        ("decisions", 1),
        ("events", 2),
        ("operations", 1),
        ("notification_projection", 1),
    ] {
        assert_eq!(
            database
                .connection
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row
                    .get::<_, i64>(0))?,
            expected
        );
    }
    Ok(())
}

#[test]
fn writer_admission_byte_pressure_rejects_then_recovers() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    writer
        .pending_bytes
        .store(8 * 1024 * 1024, Ordering::Relaxed);
    assert!(matches!(
        run(writer.submit(DbRequest::ReadStatus))?,
        Err(Error::StoreBusy)
    ));
    writer.pending_bytes.store(0, Ordering::Relaxed);
    assert_eq!(status(&writer)?.cursor.seq, 0);
    let mut oversized = request(&status(&writer)?.cursor.generation, fixture.clock.now())?;
    if let Asker::External { caller_host, .. } = &mut oversized.input.asker {
        *caller_host = "x".repeat(1024 * 1024);
    }
    assert!(matches!(
        run(writer.submit(DbRequest::CreateDecision(oversized)))?,
        Err(Error::InvalidRequest("payload"))
    ));
    assert_eq!(status(&writer)?.cursor.seq, 0);
    Ok(())
}

fn direct_subscription(database: &mut Database, requested: Option<Cursor>) -> Result<Subscription> {
    let (pin_tx, pin_rx) = mpsc::sync_channel(1);
    let (registered_tx, registered_rx) = mpsc::sync_channel(1);
    let (reply_tx, reply_rx) = oneshot::channel();
    database.readers[0].submit(ReadJob::Subscribe {
        request: SnapshotRequest {
            cursor: requested,
            principal: authorization().principal_key,
            global_bytes: database.global_bytes.clone(),
            materialization: database.materialization.clone(),
            initial_bytes: database.initial_bytes.clone(),
            seam: None,
        },
        pinned: pin_tx,
        registered: registered_rx,
        reply: Reply(reply_tx),
    });
    let (_, subscriber) = pin_rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| Error::Closed)??;
    database.subscribers.push(subscriber);
    registered_tx.send(()).map_err(|_| Error::Closed)?;
    let response = reply_rx.blocking_recv().map_err(|_| Error::Closed)?;
    match response.result? {
        DbReply::Subscription(subscription) => Ok(subscription),
        _ => Err(Error::Closed),
    }
}

#[test]
fn checkpointed_large_wal_recovers_subscription_admission_repeatedly() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    let generation = cursor(&database.connection)?.0.generation;
    let mut healthy = direct_subscription(&mut database, None)?;
    assert!(matches!(
        run(healthy.next())?,
        Some(Frame::SnapshotBegin(_))
    ));
    assert!(matches!(run(healthy.next())?, Some(Frame::SnapshotEnd(_))));
    database
        .connection
        .execute_batch("CREATE TABLE pressure(bytes BLOB)")?;
    for seq in 1..=3 {
        database
            .connection
            .execute("INSERT INTO pressure VALUES(zeroblob(35000000))", [])?;
        let pinned = if seq == 2 {
            let connection = Connection::open_with_flags(
                fixture.paths.database(),
                OpenFlags::SQLITE_OPEN_READ_ONLY,
            )?;
            connection.execute_batch("BEGIN")?;
            cursor(&connection)?;
            Some(connection)
        } else {
            None
        };
        let (frames, checkpointed): (i64, i64) =
            database
                .connection
                .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |row| {
                    Ok((row.get(1)?, row.get(2)?))
                })?;
        assert_eq!(frames, checkpointed);
        assert!(database.wal_bytes() > 32 * 1024 * 1024);
        database.checkpoint()?;
        assert_eq!(database.outstanding_wal_bytes, 0);
        if pinned.is_some() {
            assert!(database.wal_bytes() > 32 * 1024 * 1024);
        } else {
            assert_eq!(database.wal_bytes(), 0);
        }
        let (reply_tx, reply_rx) = oneshot::channel();
        let pending = Arc::new(AtomicUsize::new(0));
        let subscribe_request = DbRequest::SnapshotAndSubscribe {
            authorization: authorization(),
            cursor: None,
        };
        database.handle(Envelope {
            charge: RequestCharge::reserve(&subscribe_request, &pending)?,
            request: subscribe_request,
            reply: Reply(reply_tx),
        });
        let mut subscriber = match reply_rx.blocking_recv()?.result? {
            DbReply::Subscription(subscriber) => subscriber,
            _ => return Err("missing subscription".into()),
        };
        loop {
            match run(subscriber.next())? {
                Some(Frame::SnapshotEnd(_)) => break,
                Some(Frame::SnapshotBegin(_) | Frame::SnapshotChunk(_)) => (),
                _ => return Err("incomplete snapshot".into()),
            }
        }
        let receipt = database.create_decision(request(&generation, fixture.clock.now())?)?;
        assert_eq!(receipt.cursor.seq, seq * 2);
        for subscription in [&mut healthy, &mut subscriber] {
            assert_eq!(decision_event(subscription)?.cursor, receipt.cursor);
        }
        drop(pinned);
        database.checkpoint()?;
        assert_eq!(database.global_bytes.load(Ordering::Acquire), 0);
    }
    Ok(())
}

fn replace_directory(paths: &Paths, name: &str) -> Result<()> {
    std::fs::rename(
        paths.home().join(name),
        paths.home().join(format!("{name}.saved")),
    )?;
    std::fs::create_dir(paths.home().join(name))?;
    std::fs::set_permissions(
        paths.home().join(name),
        std::fs::Permissions::from_mode(0o700),
    )?;
    Ok(())
}

#[test]
fn directory_replacement_fences_acquisition_open_and_existing_owner() -> TestResult {
    for name in ["run", "state"] {
        for phase in 0..3 {
            let fixture = Fixture::new()?;
            let second = Paths::resolve(
                fixture.paths.home(),
                std::fs::metadata(&fixture.root)?.uid(),
            )?;
            if phase == 0 {
                fixture.paths.validate()?;
                replace_directory(&fixture.paths, name)?;
                assert!(matches!(
                    second.acquire_owner(),
                    Err(crate::paths::Error::Substituted)
                ));
            } else if phase == 1 {
                let owner = fixture.paths.acquire_owner()?;
                fixture.paths.prepare_database()?;
                replace_directory(&fixture.paths, name)?;
                assert!(matches!(
                    Database::open(
                        fixture.paths.clone(),
                        "host-test".into(),
                        fixture.clock.clone(),
                        owner,
                        DecisionLimits::default()
                    ),
                    Err(Error::Paths(crate::paths::Error::Substituted))
                ));
            } else {
                let mut database = fixture.database()?;
                let generation = cursor(&database.connection)?.0.generation;
                replace_directory(&fixture.paths, name)?;
                assert!(matches!(
                    second.acquire_owner(),
                    Err(crate::paths::Error::Substituted)
                ));
                let fresh = Paths::resolve(
                    fixture.paths.home(),
                    std::fs::metadata(&fixture.root)?.uid(),
                )?;
                assert!(matches!(
                    fresh.acquire_owner(),
                    Err(crate::paths::Error::OwnerBusy)
                ));
                assert!(matches!(
                    database._owner.validate(),
                    Err(crate::paths::Error::Substituted)
                ));
                assert!(matches!(
                    database.create_decision(request(&generation, fixture.clock.now())?),
                    Err(Error::Paths(crate::paths::Error::Substituted))
                ));
                assert!(matches!(
                    database.maintain(),
                    Err(Error::Paths(crate::paths::Error::Substituted))
                ));
                assert!(matches!(
                    database.checkpoint(),
                    Err(Error::Paths(crate::paths::Error::Substituted))
                ));
                assert_eq!(cursor(&database.connection)?.0.seq, 0);
            }
        }
    }
    Ok(())
}

#[test]
fn substituted_lock_inode_fences_owner() -> TestResult {
    let fixture = Fixture::new()?;
    let owner = fixture.paths.acquire_owner()?;
    let path = fixture.paths.home().join("run/owner.lock");
    std::fs::rename(&path, fixture.paths.home().join("run/owner.saved"))?;
    std::fs::write(&path, [])?;
    assert!(matches!(
        owner.validate(),
        Err(crate::paths::Error::Substituted)
    ));
    assert!(matches!(
        fixture.paths.acquire_owner(),
        Err(crate::paths::Error::OwnerBusy)
    ));
    Ok(())
}

#[test]
fn cached_observation_replay_cannot_bypass_owner_admission() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    database.connection.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,created_at,updated_at,policy_revision) VALUES('generation','cache-operation','cache-request',1000,'external:fixture','hash',x'7b7d','start','succeeded','confirmed',1,1000,1000,0)", [])?;
    database.connection.execute("INSERT INTO units VALUES('cache-unit','fixture','local','{}','cache-launch','session','%1','live',NULL,2,1000,NULL,'cache-operation')", [])?;
    database.connection.execute("INSERT INTO unit_launches(id,operation_id,unit_id,phase,created_at) VALUES('cache-launch','cache-operation','cache-unit','released',1000)", [])?;
    let commit = |revision| crate::observations::Request::Commit {
        projection: Box::new(crate::observations::Projection {
            fence: crate::observations::Fence {
                unit: "cache-unit".into(),
                launch: "cache-launch".into(),
                session: Some("session".into()),
                unit_revision: 2,
                revision,
            },
            runtime: "fixture".into(),
            data: serde_json::json!({"complete":true}),
        }),
        events: vec![],
        retain: None,
        reset: false,
    };
    database
        .observation_commits
        .apply(&mut database.connection, commit(0), 1000)?;
    database
        .observation_commits
        .apply(&mut database.connection, commit(1), 1000)?;
    assert!(
        database
            .observation_commits
            .replay(&database.connection, &commit(1))?
            .is_some()
    );
    let path = fixture.paths.home().join("run/owner.lock");
    std::fs::rename(&path, fixture.paths.home().join("run/owner.saved"))?;
    std::fs::write(&path, [])?;
    let request = DbRequest::Observations(commit(1));
    let charge = RequestCharge::reserve(&request, &Arc::new(AtomicUsize::new(0)))?;
    let (reply, result) = oneshot::channel();
    database.handle(Envelope {
        request,
        reply: Reply(reply),
        charge,
    });
    assert!(matches!(
        result.blocking_recv()?.result,
        Err(Error::Paths(crate::paths::Error::Substituted))
    ));
    Ok(())
}

#[test]
fn unit_and_observation_admission_rejects_a_substituted_owner() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let path = fixture.paths.home().join("run/owner.lock");
    std::fs::rename(&path, fixture.paths.home().join("run/owner.saved"))?;
    std::fs::write(&path, [])?;
    for request in [
        DbRequest::UnitsRevision,
        DbRequest::Units(crate::units::Request::Read),
        DbRequest::UnitsAudit,
        DbRequest::Observations(crate::observations::Request::Read("unit".into())),
    ] {
        assert!(matches!(
            writer.submit_blocking(request),
            Err(Error::Paths(crate::paths::Error::Substituted))
        ));
    }
    Ok(())
}

#[test]
fn live_publication_gap_forces_resync_before_later_mutation() -> TestResult {
    for commit_error in [false, true] {
        let fixture = Fixture::new()?;
        let mut database = fixture.database()?;
        let before = cursor(&database.connection)?.0;
        let mut live = direct_subscription(&mut database, Some(before.clone()))?;
        assert!(matches!(run(live.next())?, Some(Frame::CaughtUp(_))));
        let uncertain = request(&before.generation, fixture.clock.now())?;
        if commit_error {
            database
                .connection
                .wal_hook(Some(|_: &mut rusqlite::hooks::Wal, _: i32| {
                    Err(rusqlite::Error::SqliteFailure(
                        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_IOERR),
                        None,
                    ))
                }))?;
            let outcome = database.create_decision(uncertain.clone());
            assert!(matches!(&outcome, Err(Error::Sqlite(_))), "{outcome:?}");
            database
                .connection
                .wal_hook(None::<fn(&mut rusqlite::hooks::Wal, i32) -> rusqlite::Result<()>>)?;
        } else {
            database.fault = Fault::DropPublish;
            assert!(matches!(
                database.create_decision(uncertain.clone()),
                Err(Error::Closed)
            ));
            database.fault = Fault::None;
        }
        assert!(database.uncertain_commit.is_some());
        let observer = Connection::open_with_flags(
            fixture.paths.database(),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        for (table, expected) in [
            ("decisions", 1),
            ("events", 2),
            ("operations", 1),
            ("notification_projection", 1),
        ] {
            assert_eq!(
                observer.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row
                    .get::<_, i64>(0))?,
                expected
            );
        }
        let next = database.create_decision(request(&before.generation, fixture.clock.now())?)?;
        assert_eq!(next.cursor.seq, 4);
        assert!(database.uncertain_commit.is_none());
        assert!(matches!(run(live.next())?, Some(Frame::ResyncRequired)));
        assert!(run(live.next())?.is_none());
        let reconciled = database.create_decision(uncertain)?;
        assert_eq!(reconciled.cursor.seq, 2);
        assert!(
            lookup_operation(
                &database.connection,
                &authorization(),
                &reconciled.operation_id
            )?
            .result
            .is_some()
        );
        let mut replay = direct_subscription(&mut database, Some(before))?;
        for seq in [2, 4] {
            assert!(decision_event(&mut replay)?.cursor.seq == seq);
        }
        assert!(matches!(run(replay.next())?, Some(Frame::CaughtUp(cursor)) if cursor.seq == 4));
        assert_eq!(cursor(&database.connection)?.0.seq, 4);
    }
    Ok(())
}

fn submit_status(database: &Database, reader: usize) -> oneshot::Receiver<Response> {
    let (reply, receiver) = oneshot::channel();
    database.readers[reader].submit(ReadJob::Status {
        now: database.clock.now(),
        materialization: database.materialization.clone(),
        initial_bytes: database.initial_bytes.clone(),
        reply: Reply(reply),
    });
    receiver
}

#[test]
fn status_replies_share_snapshot_budget_until_delivery_or_cancellation() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    let generation = cursor(&database.connection)?.0.generation;
    let mut seed = request(&generation, fixture.clock.now())?;
    seed.input.question = "界".repeat(200);
    seed.input.recommendation = "界".repeat(600);
    seed.input.context = "界".repeat(400);
    seed.input.options = vec!["界".repeat(200); 6];
    let receipt = database.create_decision(seed)?;
    database.connection.execute("UPDATE decisions SET status='answered',answer='confirmed',answered_at=updated_at,answered_by='operator:test'", [])?;
    database.connection.execute("WITH RECURSIVE copies(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM copies WHERE n<1300) INSERT INTO decisions(id,host,asker_key,asker_kind,asker,question,recommendation,options,context,status,revision,created_at,updated_at,delivery,answer,answered_at,answered_by) SELECT 'copy-'||n,host,asker_key,asker_kind,asker,question,recommendation,options,context,status,revision,created_at,updated_at,delivery,answer,answered_at,answered_by FROM copies,decisions WHERE id=?1", [&receipt.result.id])?;
    let held_snapshot = direct_subscription(&mut database, None)?;
    let snapshot_bytes = database.initial_bytes.load(Ordering::Acquire);
    assert!(snapshot_bytes > 8 * 1024 * 1024);
    assert!(snapshot_bytes < 16 * 1024 * 1024);
    let first = submit_status(&database, 0);
    let second = submit_status(&database, 1);
    assert!(matches!(
        first.blocking_recv()?.result,
        Err(Error::StoreBusy)
    ));
    assert!(matches!(
        second.blocking_recv()?.result,
        Err(Error::StoreBusy)
    ));
    assert_eq!(
        database.initial_bytes.load(Ordering::Acquire),
        snapshot_bytes
    );
    drop(held_snapshot);
    assert_eq!(database.initial_bytes.load(Ordering::Acquire), 0);
    let mut retained = submit_status(&database, 0);
    let until = Instant::now() + Duration::from_secs(5);
    while !retained.is_terminated() {
        if database.materialization.admitted.load(Ordering::Acquire) == 0
            && database.initial_bytes.load(Ordering::Acquire) > 8 * 1024 * 1024
        {
            break;
        }
        if Instant::now() >= until {
            return Err("status did not materialize".into());
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(database.initial_bytes.load(Ordering::Acquire) <= 16 * 1024 * 1024);
    assert!(matches!(
        submit_status(&database, 1).blocking_recv()?.result,
        Err(Error::StoreBusy)
    ));
    let response = retained.try_recv()?;
    assert!(
        matches!(&response.result, Ok(DbReply::Status(status)) if status.decisions.len() == 1301)
    );
    drop(response);
    assert_eq!(database.initial_bytes.load(Ordering::Acquire), 0);
    let cancelled = submit_status(&database, 0);
    let until = Instant::now() + Duration::from_secs(5);
    while database.initial_bytes.load(Ordering::Acquire) < 8 * 1024 * 1024
        || database.materialization.admitted.load(Ordering::Acquire) != 0
    {
        if Instant::now() >= until {
            return Err("cancelled reply did not materialize".into());
        }
        thread::sleep(Duration::from_millis(5));
    }
    drop(cancelled);
    assert_eq!(database.initial_bytes.load(Ordering::Acquire), 0);
    let active = MaterializationGuard::acquire(database.materialization.clone())?;
    let waiting = submit_status(&database, 0);
    let until = Instant::now() + Duration::from_secs(2);
    while database.materialization.admitted.load(Ordering::Acquire) != 2 {
        if Instant::now() >= until {
            return Err("missing waiting materialization".into());
        }
        thread::sleep(Duration::from_millis(1));
    }
    assert!(matches!(
        submit_status(&database, 1).blocking_recv()?.result,
        Err(Error::StoreBusy)
    ));
    drop(waiting);
    drop(active);
    drop(database);
    Ok(())
}

#[test]
fn sqlite_first_step_and_empty_read_are_interrupted_by_deadline_and_pressure() -> TestResult {
    for pressure in [false, true] {
        for empty in [false, true] {
            let fixture = Fixture::new()?;
            let mut database = fixture.database()?;
            let generation = cursor(&database.connection)?.0.generation;
            database
                .connection
                .execute_batch("CREATE TABLE pressure(bytes BLOB)")?;
            database.checkpoint()?;
            let (pinned, receiver) = mpsc::sync_channel(1);
            let (reply, result) = oneshot::channel();
            database.readers[0].submit(ReadJob::Stall {
                empty,
                pinned,
                reply: Reply(reply),
            });
            receiver.recv_timeout(Duration::from_secs(2))?;
            let start = Instant::now();
            assert!(matches!(
                submit_status(&database, 1).blocking_recv()?.result,
                Ok(DbReply::Status(_))
            ));
            let committed = database.create_decision(request(&generation, fixture.clock.now())?)?;
            assert_eq!(committed.cursor.seq, 2);
            if pressure {
                database
                    .connection
                    .execute("INSERT INTO pressure VALUES(zeroblob(35000000))", [])?;
                database.checkpoint()?;
                assert!(database.outstanding_wal_bytes >= 32 * 1024 * 1024);
            }
            assert!(matches!(
                result.blocking_recv()?.result,
                Err(Error::StoreBusy)
            ));
            assert!(
                start.elapsed()
                    < if pressure {
                        Duration::from_secs(2)
                    } else {
                        Duration::from_millis(5500)
                    }
            );
            if !pressure {
                assert!(start.elapsed() >= Duration::from_millis(4800));
            }
            database.checkpoint()?;
            assert_eq!(database.outstanding_wal_bytes, 0);
            assert!(matches!(
                submit_status(&database, 0).blocking_recv()?.result,
                Ok(DbReply::Status(_))
            ));
            let plan: String = database.connection.query_row(
                "EXPLAIN QUERY PLAN SELECT id FROM decisions ORDER BY created_at,id",
                [],
                |row| row.get(3),
            )?;
            assert!(plan.contains("decisions_order"));
        }
    }
    Ok(())
}

#[test]
#[ignore]
fn sequential_ask_latency() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    database.limits = DecisionLimits {
        max_open: 1000,
        max_open_external: 1000,
    };
    let generation = cursor(&database.connection)?.0.generation;
    let mut samples = Vec::with_capacity(1000);
    for _ in 0..1000 {
        let request = request(&generation, fixture.clock.now())?;
        let start = Instant::now();
        database.create_decision(request)?;
        samples.push(start.elapsed().as_nanos());
    }
    samples.sort_unstable();
    println!(
        "1000 sequential asks: p50={} ns p95={} ns",
        samples[499], samples[949]
    );
    Ok(())
}

#[test]
fn small_mutations_skip_checkpoints_until_clock_cadence() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    database.limits = DecisionLimits {
        max_open: 50,
        max_open_external: 50,
    };
    let generation = cursor(&database.connection)?.0.generation;
    for _ in 0..50 {
        database.create_decision(request(&generation, fixture.clock.now())?)?;
        database.checkpoint_if_due(0)?;
    }
    assert!(database.outstanding_wal_bytes < 4 * 1024 * 1024);
    assert_eq!(database.checkpoint_count, 0);
    fixture.clock.set(fixture.clock.now() + 29);
    database.checkpoint_if_due(0)?;
    assert_eq!(database.checkpoint_count, 0);
    fixture.clock.set(fixture.clock.now() + 1);
    database.checkpoint_if_due(0)?;
    assert_eq!(database.checkpoint_count, 1);
    database.checkpoint_if_due(0)?;
    assert_eq!(database.checkpoint_count, 1);
    Ok(())
}

#[test]
fn wal_growth_checkpoints_once_per_four_mib_of_outstanding_growth() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    database
        .connection
        .execute_batch("CREATE TABLE pressure(bytes BLOB)")?;
    database
        .connection
        .execute("INSERT INTO pressure VALUES(zeroblob(3000000))", [])?;
    database.checkpoint_if_due(0)?;
    assert_eq!(database.checkpoint_count, 0);
    let pinned =
        Connection::open_with_flags(fixture.paths.database(), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    pinned.execute_batch("BEGIN")?;
    cursor(&pinned)?;
    database
        .connection
        .execute("INSERT INTO pressure VALUES(zeroblob(1500000))", [])?;
    database.checkpoint_if_due(0)?;
    assert_eq!(database.checkpoint_count, 1);
    assert!(database.outstanding_wal_bytes > 0);
    database.checkpoint_if_due(0)?;
    assert_eq!(database.checkpoint_count, 1);
    database
        .connection
        .execute("INSERT INTO pressure VALUES(zeroblob(4500000))", [])?;
    database.checkpoint_if_due(0)?;
    assert_eq!(database.checkpoint_count, 2);
    database.checkpoint_if_due(0)?;
    assert_eq!(database.checkpoint_count, 2);
    pinned.execute_batch("ROLLBACK")?;
    Ok(())
}

#[test]
fn write_backpressure_checkpoints_before_refusing_reserved_growth() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    let generation = cursor(&database.connection)?.0.generation;
    database
        .connection
        .execute_batch("CREATE TABLE pressure(bytes BLOB)")?;
    let pinned =
        Connection::open_with_flags(fixture.paths.database(), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    pinned.execute_batch("BEGIN")?;
    cursor(&pinned)?;
    database
        .connection
        .execute("INSERT INTO pressure VALUES(zeroblob(63000000))", [])?;
    database.checkpoint_if_due(0)?;
    assert_eq!(database.checkpoint_count, 1);
    assert!(database.outstanding_wal_bytes < 64 * 1024 * 1024);
    let before = cursor(&database.connection)?.0;
    assert!(matches!(
        database.create_decision(request(&generation, fixture.clock.now())?),
        Err(Error::StoreBusy)
    ));
    assert_eq!(database.checkpoint_count, 2);
    assert_eq!(cursor(&database.connection)?.0, before);
    pinned.execute_batch("ROLLBACK")?;
    database.create_decision(request(&generation, fixture.clock.now())?)?;
    assert_eq!(database.checkpoint_count, 3);
    assert_eq!(cursor(&database.connection)?.0.seq, before.seq + 2);
    Ok(())
}

#[test]
fn read_pressure_cancels_without_waiting_for_checkpoint_cadence() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    database
        .connection
        .execute_batch("CREATE TABLE pressure(bytes BLOB)")?;
    let (pinned, receiver) = mpsc::sync_channel(1);
    let (reply, result) = oneshot::channel();
    database.readers[0].submit(ReadJob::Stall {
        empty: true,
        pinned,
        reply: Reply(reply),
    });
    receiver.recv_timeout(Duration::from_secs(2))?;
    database
        .connection
        .execute("INSERT INTO pressure VALUES(zeroblob(31000000))", [])?;
    database.checkpoint_if_due(0)?;
    assert_eq!(database.checkpoint_count, 1);
    assert!(database.outstanding_wal_bytes < 32 * 1024 * 1024);
    database
        .connection
        .execute("INSERT INTO pressure VALUES(zeroblob(3000000))", [])?;
    let start = Instant::now();
    database.checkpoint_if_due(0)?;
    assert_eq!(database.checkpoint_count, 1);
    assert!(database.outstanding_wal_bytes >= 32 * 1024 * 1024);
    assert!(matches!(
        result.blocking_recv()?.result,
        Err(Error::StoreBusy)
    ));
    assert!(start.elapsed() < Duration::from_secs(2));
    Ok(())
}

#[test]
fn operation_list_enforces_scope_and_state_in_sql() -> TestResult {
    let fixture = Fixture::new()?;
    let mut database = fixture.database()?;
    let generation = cursor(&database.connection)?.0.generation;
    let first = database.create_decision(request(&generation, fixture.clock.now())?)?;
    let mut unit_request = request(&generation, fixture.clock.now())?;
    unit_request.authorization.principal_key = "unit:unit-test:launch-test".into();
    unit_request.authorization.asker_key = "unit:unit-test".into();
    unit_request.input.asker = Asker::Unit {
        unit: "unit-test".into(),
    };
    let second = database.create_decision(unit_request)?;
    let auth = authorization();
    assert!(
        list_operations(&database.connection, &auth, OperationState::Unknown, None)?.is_empty()
    );
    let external = list_operations(&database.connection, &auth, OperationState::All, None)?;
    assert_eq!(external.len(), 1);
    assert_eq!(external[0].id, first.operation_id);
    assert!(
        list_operations(
            &database.connection,
            &auth,
            OperationState::All,
            Some("unit-test")
        )?
        .is_empty()
    );
    let mut unit = auth.clone();
    unit.inspect = InspectionScope::Unit("unit-test".into());
    assert_eq!(
        list_operations(&database.connection, &unit, OperationState::All, None)?[0].id,
        second.operation_id
    );
    let mut operator = auth;
    operator.inspect = InspectionScope::Operator;
    assert_eq!(
        list_operations(&database.connection, &operator, OperationState::All, None)?.len(),
        2
    );
    assert_eq!(
        list_operations(
            &database.connection,
            &operator,
            OperationState::All,
            Some("unit-test")
        )?
        .len(),
        1
    );
    database.connection.execute(
        "UPDATE operations SET phase='running',outcome='unknown' WHERE id=?1",
        [&second.operation_id],
    )?;
    assert_eq!(
        list_operations(
            &database.connection,
            &operator,
            OperationState::Unknown,
            None
        )?
        .len(),
        1
    );
    assert_eq!(
        list_operations(
            &database.connection,
            &operator,
            OperationState::Running,
            None
        )?
        .len(),
        1
    );
    assert!(
        list_operations(
            &database.connection,
            &operator,
            OperationState::All,
            Some("unit%")
        )?
        .is_empty()
    );
    Ok(())
}

#[test]
fn launch_roots_survive_restart_and_v1_migration() -> TestResult {
    let fixture = Fixture::new()?;
    let database = fixture.database()?;
    database
        .connection
        .execute("UPDATE meta SET schema_version=1", [])?;
    database.connection.execute("DROP TABLE launch_roots", [])?;
    drop(database);
    let mut database = fixture.database()?;
    let root = LaunchRoot {
        launch_id: "launch-test".into(),
        unit_id: "unit-test".into(),
        pid: 42,
        native_start: "time:100:400".into(),
        boot_id: "boot-test".into(),
        uid: 501,
        gid: 20,
        capabilities: Some(["ask".into()].into_iter().collect()),
        oneshot: true,
        read_only: true,
        created_at: fixture.clock.now(),
    };
    register_launch_root(&mut database.connection, root.clone(), fixture.clock.now())?;
    assert!(
        register_launch_root(&mut database.connection, root.clone(), fixture.clock.now()).is_err()
    );
    drop(database);
    database = fixture.database()?;
    let roots = load_launch_roots(&database.connection)?;
    assert_eq!(roots, vec![root.clone()]);
    assert_eq!(
        roots[0].managed()?.restrictions.capabilities,
        root.capabilities
    );
    let mut invalid = root;
    invalid.launch_id = "other-launch".into();
    invalid.native_start = "time:100:1000000".into();
    assert!(register_launch_root(&mut database.connection, invalid, fixture.clock.now()).is_err());
    assert_eq!(load_launch_roots(&database.connection)?.len(), 1);
    Ok(())
}

#[test]
fn dry_run_checks_readiness_without_consuming_key_or_advancing_state() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let before = status(&writer)?;
    let mut request = request(&before.cursor.generation, fixture.clock.now())?;
    assert!(matches!(
        run(writer.submit(DbRequest::ValidateDecision(request.clone())))??,
        DbReply::DecisionValidated
    ));
    let after = status(&writer)?;
    assert_eq!(after.cursor, before.cursor);
    assert!(after.decisions.is_empty());
    assert!(matches!(
        run(writer.submit(DbRequest::ListOperations {
            authorization: authorization(),
            state: OperationState::All,
            unit: None,
        }))??,
        DbReply::Operations(rows) if rows.is_empty()
    ));
    request.input.question = "A different deliberate question?".into();
    let receipt = committed(&writer, request.clone())?;
    assert_eq!(receipt.cursor.seq, before.cursor.seq + 2);
    for _ in 1..DecisionLimits::default().max_open {
        request.key = RequestKey::generate(fixture.clock.now())?;
        committed(&writer, request.clone())?;
    }
    request.key = RequestKey::generate(fixture.clock.now())?;
    assert!(matches!(
        run(writer.submit(DbRequest::ValidateDecision(request)))?,
        Err(Error::AskCap)
    ));
    drop(writer);
    Ok(())
}

#[test]
fn service_stop_durable_retry_conflict_and_inspection() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let generation = status(&writer)?.cursor.generation;
    let mut auth = authorization();
    auth.inspect = InspectionScope::Operator;
    let stop = ServiceStop {
        authorization: auth.clone(),
        generation: generation.clone(),
        key: RequestKey::generate(fixture.clock.now())?,
        dry_run: false,
    };
    let receipt = match run(writer.submit(DbRequest::ServiceStop(stop.clone())))?? {
        DbReply::ServiceStopped {
            receipt: Some(receipt),
            shutdown: true,
        } => receipt,
        _ => return Err("stop receipt missing".into()),
    };
    drop(writer);
    let writer = fixture.writer()?;
    let retried = match run(writer.submit(DbRequest::ServiceStop(stop.clone())))?? {
        DbReply::ServiceStopped {
            receipt: Some(receipt),
            shutdown: false,
        } => receipt,
        _ => return Err("retry receipt missing".into()),
    };
    assert_eq!(receipt, retried);
    let inspected = run(writer.submit(DbRequest::LookupOperation {
        authorization: auth,
        operation_id: receipt.operation_id.clone(),
    }))??;
    let DbReply::Operation(operation) = inspected else {
        return Err("inspection missing".into());
    };
    assert_eq!(operation.phase, "succeeded");
    assert_eq!(operation.result, Some(serde_json::to_string(&receipt)?));
    let mut changed = stop.clone();
    changed.authorization.principal_key.push_str(":other");
    assert!(matches!(
        run(writer.submit(DbRequest::ServiceStop(changed)))?,
        Err(Error::IdempotencyConflict("payload_or_principal"))
    ));
    let mut changed = stop.clone();
    changed.key.issued_at += 1;
    assert!(matches!(
        run(writer.submit(DbRequest::ServiceStop(changed)))?,
        Err(Error::IdempotencyConflict("payload_or_principal"))
    ));
    let mut changed = stop.clone();
    changed.key.random = "bad".into();
    assert!(matches!(
        run(writer.submit(DbRequest::ServiceStop(changed)))?,
        Err(Error::InvalidRequest("request_key"))
    ));
    let mut changed = stop.clone();
    changed.key = RequestKey::generate(fixture.clock.now().saturating_sub(86401))?;
    assert!(matches!(
        run(writer.submit(DbRequest::ServiceStop(changed)))?,
        Err(Error::IdempotencyConflict("key_expired"))
    ));
    let mut changed = stop.clone();
    changed.generation.push_str("-changed");
    assert!(matches!(
        run(writer.submit(DbRequest::ServiceStop(changed)))?,
        Err(Error::IdempotencyConflict("generation"))
    ));
    let mut changed = stop.clone();
    changed.key = RequestKey::generate(fixture.clock.now())?;
    changed.authorization.policy_revision = 1;
    assert!(matches!(
        run(writer.submit(DbRequest::ServiceStop(changed)))?,
        Err(Error::RevisionChanged)
    ));
    let before = status(&writer)?;
    fixture.clock.set(fixture.clock.now() + 1);
    let mut changed = stop;
    changed.key = RequestKey::generate(fixture.clock.now())?;
    changed.dry_run = true;
    assert!(matches!(
        run(writer.submit(DbRequest::ServiceStop(changed)))??,
        DbReply::ServiceStopped {
            receipt: None,
            shutdown: false
        }
    ));
    assert_eq!(status(&writer)?.clock_floor, before.clock_floor);
    assert_eq!(status(&writer)?.cursor.seq, 1);
    let DbReply::Operations(rows) = run(writer.submit(DbRequest::ListOperations {
        authorization: authorization(),
        state: OperationState::All,
        unit: None,
    }))??
    else {
        return Err("list missing".into());
    };
    assert_eq!(rows.len(), 1);
    Ok(())
}

#[test]
fn launch_roots_read_only_preserves_old_schema_and_clock() -> TestResult {
    let fixture = Fixture::new()?;
    let database = fixture.database()?;
    let root = LaunchRoot {
        launch_id: "fixture-launch".into(),
        unit_id: "fixture-unit".into(),
        pid: 42,
        native_start: "ticks:1".into(),
        boot_id: "fixture-boot".into(),
        uid: std::fs::metadata(fixture.paths.home())?.uid(),
        gid: 42,
        capabilities: None,
        oneshot: false,
        read_only: false,
        created_at: fixture.clock.now(),
    };
    database
        .connection
        .execute("UPDATE meta SET schema_version=1,clock_floor=1", [])?;
    database.connection.execute(
        "INSERT INTO launch_roots VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![
            root.launch_id,
            root.unit_id,
            root.pid,
            root.native_start,
            root.boot_id,
            root.uid,
            root.gid,
            "[null,false,false]",
            db(root.created_at)?
        ],
    )?;
    drop(database);
    let before = std::fs::read(fixture.paths.database())?;
    let entries = std::fs::read_dir(fixture.paths.home().join("state"))?.count();
    fixture.clock.set(fixture.clock.now() + 1000);
    assert_eq!(
        read_launch_roots(fixture.paths.home(), root.uid)?,
        vec![root]
    );
    assert_eq!(std::fs::read(fixture.paths.database())?, before);
    assert_eq!(
        std::fs::read_dir(fixture.paths.home().join("state"))?.count(),
        entries
    );
    let connection =
        Connection::open_with_flags(fixture.paths.database(), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let meta: (u64, u64) =
        connection.query_row("SELECT schema_version,clock_floor FROM meta", [], |row| {
            Ok((unsigned(row, 0)?, unsigned(row, 1)?))
        })?;
    assert_eq!(meta, (1, 1));
    Ok(())
}

#[test]
fn identity_reads_checkpointed_database_without_shared_memory() -> TestResult {
    let fixture = Fixture::new()?;
    let database = fixture.database()?;
    database
        .connection
        .execute("UPDATE meta SET policy_revision=7", [])?;
    database
        .connection
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
    drop(database);
    let shm = fixture.paths.home().join("state/control.sqlite3-shm");
    if shm.exists() {
        std::fs::remove_file(&shm)?;
    }
    let before = std::fs::read(fixture.paths.database())?;
    let entries = std::fs::read_dir(fixture.paths.home().join("state"))?.count();
    let uid = std::fs::metadata(fixture.paths.home())?.uid();
    assert!(read_launch_roots(fixture.paths.home(), uid)?.is_empty());
    assert!(read_helper_roots(fixture.paths.home(), uid)?.is_empty());
    assert_eq!(std::fs::read(fixture.paths.database())?, before);
    assert!(!shm.exists());
    assert_eq!(
        std::fs::read_dir(fixture.paths.home().join("state"))?.count(),
        entries
    );
    Ok(())
}

#[test]
fn identity_reads_preserve_offline_wal_and_exclude_a_writer() -> TestResult {
    let source = Fixture::new()?;
    let database = source.database()?;
    let root = LaunchRoot {
        launch_id: "fixture-offline-launch".into(),
        unit_id: "fixture-offline-unit".into(),
        pid: 42,
        native_start: "ticks:1".into(),
        boot_id: "fixture-boot".into(),
        uid: std::fs::metadata(source.paths.home())?.uid(),
        gid: 42,
        capabilities: None,
        oneshot: false,
        read_only: false,
        created_at: source.clock.now(),
    };
    database.connection.execute(
        "INSERT INTO launch_roots VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![
            root.launch_id,
            root.unit_id,
            root.pid,
            root.native_start,
            root.boot_id,
            root.uid,
            root.gid,
            "[null,false,false]",
            db(root.created_at)?
        ],
    )?;
    assert_eq!(
        read_launch_roots(source.paths.home(), root.uid)?,
        vec![root.clone()]
    );
    let target = Fixture::new()?;
    std::fs::copy(source.paths.database(), target.paths.database())?;
    std::fs::copy(source.paths.wal(), target.paths.wal())?;
    let before = std::fs::read(target.paths.database())?;
    let wal = std::fs::read(target.paths.wal())?;
    assert!(!wal.is_empty());
    assert!(read_launch_roots(target.paths.home(), root.uid).is_err());
    assert_eq!(std::fs::read(target.paths.database())?, before);
    assert_eq!(std::fs::read(target.paths.wal())?, wal);
    assert!(
        !target
            .paths
            .home()
            .join("state/control.sqlite3-shm")
            .exists()
    );
    std::fs::copy(
        source.paths.home().join("state/control.sqlite3-shm"),
        target.paths.home().join("state/control.sqlite3-shm"),
    )?;
    assert_eq!(
        read_launch_roots(target.paths.home(), root.uid)?,
        vec![root]
    );
    let (_reader, _idle) = identity_reader(target.paths.home(), &target.paths.database())?;
    assert!(matches!(
        target.paths.acquire_owner(),
        Err(crate::paths::Error::OwnerBusy)
    ));
    Ok(())
}

#[test]
fn machine_proposal_action_is_atomic_idempotent_and_survives_restart() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let generation = status(&writer)?.cursor.generation;
    let mut create = request(&generation, fixture.clock.now())?;
    create.input.action = Some(
        serde_json::json!({"kind":"host.add","host_id":"box-b","ssh":"box-b","check":{"verdict":"fail","checks":[{"id":"tmux","area":"host","level":"fail","title":"tmux is missing","detail":"","remedy":"install tmux"}]}}),
    );
    let first = committed(&writer, create.clone())?;
    let second = committed(&writer, create.clone())?;
    assert_eq!(first.operation_id, second.operation_id);
    assert_eq!(first.result.input.action, create.input.action);
    let after = status(&writer)?;
    assert_eq!(after.decisions.len(), 1);
    assert_eq!(after.decisions[0].input.action, create.input.action);
    drop(writer);
    let restarted = fixture.writer()?;
    assert_eq!(
        status(&restarted)?.decisions[0].input.action,
        create.input.action
    );
    Ok(())
}

#[test]
fn approval_failure_remains_open_audited_and_bound_to_operator_generation() -> TestResult {
    let fixture = Fixture::new()?;
    let writer = fixture.writer()?;
    let generation = status(&writer)?.cursor.generation;
    let mut create = request(&generation, fixture.clock.now())?;
    create.input.action = Some(
        serde_json::json!({"kind":"host.add","host_id":"box-b","ssh":"box-b","check":{"verdict":"ok","checks":[]}}),
    );
    let receipt = committed(&writer, create)?;
    let key = RequestKey::generate(fixture.clock.now())?;
    let mut operator = authorization();
    operator.inspect = InspectionScope::Operator;
    let failure = || crate::doctor::proposals::Failure {
        authorization: operator.clone(),
        generation: generation.clone(),
        key: key.clone(),
        decision: receipt.result.id.clone(),
        revision: receipt.result.revision,
        failure: crate::config::document::error(
            "requirement_missing",
            "prerequisites need attention",
        ),
        check: Some(serde_json::json!({"verdict":"fail","checks":[]})),
    };
    let denied = crate::doctor::proposals::Failure {
        authorization: authorization(),
        ..failure()
    };
    assert!(matches!(
        run(writer.submit(DbRequest::HostProposalFailure(denied)))?,
        Err(Error::Refused)
    ));
    let wrong = crate::doctor::proposals::Failure {
        generation: "wrong-generation".into(),
        ..failure()
    };
    assert!(matches!(
        run(writer.submit(DbRequest::HostProposalFailure(wrong)))?,
        Err(Error::IdempotencyConflict(_))
    ));
    run(writer.submit(DbRequest::HostProposalFailure(failure())))??;
    let first = status(&writer)?;
    assert_eq!(first.decisions[0].status, "open");
    assert_eq!(first.decisions[0].revision, 2);
    assert_eq!(
        first.decisions[0]
            .input
            .action
            .as_ref()
            .map(|a| &a["error"]["code"]),
        Some(&serde_json::json!("requirement_missing"))
    );
    run(writer.submit(DbRequest::HostProposalFailure(failure())))??;
    assert_eq!(status(&writer)?.cursor, first.cursor);
    Ok(())
}

#[test]
fn completed_writer_revision_is_hidden_during_work_and_updated_after_commit() -> TestResult {
    struct PausedClock {
        gate: Mutex<Option<(mpsc::SyncSender<()>, mpsc::Receiver<()>)>>,
    }
    impl Clock for PausedClock {
        fn now(&self) -> u64 {
            if let Ok(mut gate) = self.gate.lock()
                && let Some((entered, release)) = gate.take()
            {
                let _ = entered.send(());
                let _ = release.recv_timeout(Duration::from_secs(10));
            }
            1800000000
        }
    }
    fn revision(writer: &Writer) -> Result<u64> {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Some(revision) = writer.completed_revision() {
                return Ok(revision);
            }
            if Instant::now() >= deadline {
                return Err(Error::Closed);
            }
            thread::sleep(Duration::from_millis(1));
        }
    }
    let fixture = Fixture::new()?;
    let clock = Arc::new(PausedClock {
        gate: Mutex::new(None),
    });
    let writer = Arc::new(Writer::open(
        fixture.paths.clone(),
        "host-test".into(),
        clock.clone(),
        DecisionLimits::default(),
    )?);
    let before = revision(&writer)?;
    let (entered, waiting) = mpsc::sync_channel(1);
    let (release, gate) = mpsc::sync_channel(1);
    *clock.gate.lock().map_err(|_| Error::Closed)? = Some((entered, gate));
    let request = writer.clone();
    let task = thread::spawn(move || request.submit_blocking(DbRequest::Maintain));
    waiting.recv_timeout(Duration::from_secs(2))?;
    assert_eq!(writer.completed_revision(), None);
    release.send(())?;
    task.join().map_err(|_| Error::Closed)??;
    let after = revision(&writer)?;
    assert!(after > before);
    let DbReply::UnitsRevision(authoritative) = writer.submit_blocking(DbRequest::UnitsRevision)?
    else {
        return Err(Error::Closed.into());
    };
    assert_eq!(after, authoritative);
    assert_eq!(revision(&writer)?, authoritative);
    let (entered, waiting) = mpsc::sync_channel(1);
    let (release, gate) = mpsc::sync_channel(1);
    *clock.gate.lock().map_err(|_| Error::Closed)? = Some((entered, gate));
    let request = writer.clone();
    let task = thread::spawn(move || request.submit_blocking(DbRequest::UnitsRevision));
    waiting.recv_timeout(Duration::from_secs(2))?;
    assert_eq!(writer.completed_revision(), Some(authoritative));
    release.send(())?;
    task.join().map_err(|_| Error::Closed)??;
    Ok(())
}
