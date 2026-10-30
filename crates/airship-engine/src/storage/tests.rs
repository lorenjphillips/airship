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
        fixture.paths.home().join("run/owner.lock"),
    ] {
        assert_eq!(std::fs::metadata(path)?.permissions().mode() & 0o777, 0o600);
    }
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
    assert_eq!(status.cursor.seq, 1);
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
    assert_eq!(receipt.cursor.seq, 1);
    let mut subscription = subscription(&writer, Some(before))?;
    let frame = run(subscription.next())?.ok_or("missing replay")?;
    assert!(matches!(frame,Frame::Event(event) if event.cursor.seq == 1));
    assert!(matches!(run(subscription.next())?,Some(Frame::CaughtUp(cursor)) if cursor.seq == 1));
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
    assert_eq!(database.create_decision(request)?.cursor.seq, 1);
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
    assert!(
        matches!(run(snapshot.next())?,Some(Frame::Event(event)) if event.cursor == second.cursor)
    );
    let mut replay = subscription(&writer, Some(start.clone()))?;
    let third = committed(&writer, request(&start.generation, fixture.clock.now())?)?;
    let mut seqs = Vec::new();
    while seqs.len() < 3 {
        match run(replay.next())?.ok_or("replay ended")? {
            Frame::Event(event) => seqs.push(event.cursor.seq),
            Frame::CaughtUp(cursor) => assert_eq!(cursor.seq, second.cursor.seq),
            _ => return Err("unexpected replay frame".into()),
        }
    }
    assert_eq!(
        seqs,
        vec![first.cursor.seq, second.cursor.seq, third.cursor.seq]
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
        assert_eq!(receipt.cursor.seq, index);
        assert!(
            matches!(run(healthy.next())?,Some(Frame::Event(event)) if event.cursor.seq == index)
        );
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
                reply: reply_tx,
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
            let mut subscription = match run(reply_rx)??? {
                DbReply::Subscription(subscription) => subscription,
                _ => return Err("unexpected seam reply".into()),
            };
            let third =
                database.create_decision(request(&before.generation, fixture.clock.now())?)?;
            let mut seen = std::collections::BTreeSet::new();
            loop {
                match run(subscription.next())?.ok_or("missing seam event")? {
                    Frame::SnapshotChunk(decisions) => {
                        for decision in decisions {
                            assert!(seen.insert(decision.id));
                        }
                    }
                    Frame::Event(event) => {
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
    for table in ["decisions", "events", "operations"] {
        assert_eq!(
            database
                .connection
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row
                    .get::<_, i64>(0))?,
            1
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
