use crate::decisions::{Asker, CreateDecision, Decision, DecisionInput, DecisionLimits};
use crate::events::{Cursor, Event, Frame, Subscriber, Subscription};
use crate::operations::{Authorization, Operation, hash, random_hex};
use crate::paths::{OwnerLock, Paths};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Weak, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::oneshot;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    Io(std::io::Error),
    Sqlite(rusqlite::Error),
    Json(serde_json::Error),
    Paths(crate::paths::Error),
    InvalidRequest(&'static str),
    FieldTooLong(&'static str),
    AnswerForgery,
    AskCap,
    AskCapHost,
    IdempotencyConflict(&'static str),
    RevisionChanged,
    StoreBusy,
    SchemaMismatch,
    NotFound,
    Refused,
    Random,
    Closed,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(_) => formatter.write_str("storage IO failure"),
            Self::Sqlite(_) => formatter.write_str("storage database failure"),
            Self::Json(_) => formatter.write_str("storage serialization failure"),
            other => write!(formatter, "{other:?}"),
        }
    }
}
impl std::error::Error for Error {}
impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}
impl From<crate::paths::Error> for Error {
    fn from(error: crate::paths::Error) -> Self {
        Self::Paths(error)
    }
}
impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}
impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

pub trait Clock: Send + Sync + 'static {
    fn now(&self) -> u64;
}

pub struct SystemClock;
impl Clock for SystemClock {
    fn now(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_secs())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub host_identity: String,
    pub cursor: Cursor,
    pub clock_floor: u64,
    pub clock_lag: bool,
    pub decisions: Vec<Decision>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitReceipt {
    pub operation_id: String,
    pub cursor: Cursor,
    pub result: Decision,
}

pub enum DbRequest {
    ReadStatus,
    CreateDecision(CreateDecision),
    LookupOperation {
        authorization: Authorization,
        operation_id: String,
    },
    SnapshotAndSubscribe {
        authorization: Authorization,
        cursor: Option<Cursor>,
    },
    Maintain,
    RotateGeneration,
}

pub enum DbReply {
    Status(Status),
    Committed(Box<CommitReceipt>),
    Operation(Operation),
    Subscription(Subscription),
    Maintained,
    Generation(String),
}

type Reply = oneshot::Sender<Result<DbReply>>;
struct Envelope {
    request: DbRequest,
    reply: Reply,
    charge: RequestCharge,
}

struct RequestCharge {
    bytes: usize,
    pending: Arc<AtomicUsize>,
}

impl RequestCharge {
    fn reserve(request: &DbRequest, pending: &Arc<AtomicUsize>) -> Result<Self> {
        let authorization_bytes = |authorization: &Authorization| {
            authorization.principal_key.len()
                + authorization.asker_key.len()
                + match &authorization.inspect {
                    crate::operations::InspectionScope::Unit(unit) => unit.len(),
                    _ => 0,
                }
        };
        let bytes = 1024
            + match request {
                DbRequest::CreateDecision(request) => {
                    let payload = serde_json::to_vec(&request.input)?;
                    if payload.len() > 1024 * 1024 {
                        return Err(Error::InvalidRequest("payload"));
                    }
                    payload.len()
                        + authorization_bytes(&request.authorization)
                        + request.generation.len()
                        + request.key.random.len()
                }
                DbRequest::LookupOperation {
                    authorization,
                    operation_id,
                } => authorization_bytes(authorization) + operation_id.len(),
                DbRequest::SnapshotAndSubscribe {
                    authorization,
                    cursor,
                } => {
                    authorization_bytes(authorization)
                        + cursor.as_ref().map_or(0, |cursor| cursor.generation.len())
                }
                DbRequest::ReadStatus | DbRequest::Maintain | DbRequest::RotateGeneration => 0,
            };
        pending
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                current
                    .checked_add(bytes)
                    .filter(|total| *total <= 8 * 1024 * 1024)
            })
            .map_err(|_| Error::StoreBusy)?;
        Ok(Self {
            bytes,
            pending: pending.clone(),
        })
    }
}
impl Drop for RequestCharge {
    fn drop(&mut self) {
        self.pending.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

pub struct Writer {
    sender: Option<mpsc::SyncSender<Envelope>>,
    thread: Option<JoinHandle<()>>,
    pending_bytes: Arc<AtomicUsize>,
}

impl Writer {
    pub fn open(
        paths: Paths,
        host_identity: String,
        clock: Arc<dyn Clock>,
        limits: DecisionLimits,
    ) -> Result<Self> {
        if host_identity.is_empty() || host_identity.len() > 256 {
            return Err(Error::InvalidRequest("host_identity"));
        }
        let owner = paths.acquire_owner()?;
        paths.prepare_database()?;
        let (sender, receiver) = mpsc::sync_channel(128);
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let thread =
            thread::Builder::new().name("storage-writer".into()).spawn(
                move || match Database::open(paths, host_identity, clock, owner, limits) {
                    Ok(mut database) => {
                        if ready_tx.send(Ok(())).is_ok() {
                            database.run(receiver);
                        }
                    }
                    Err(error) => {
                        let _ = ready_tx.send(Err(error));
                    }
                },
            )?;
        match ready_rx.recv().map_err(|_| Error::Closed)? {
            Ok(()) => Ok(Self {
                sender: Some(sender),
                thread: Some(thread),
                pending_bytes: Arc::new(AtomicUsize::new(0)),
            }),
            Err(error) => {
                let _ = thread.join();
                Err(error)
            }
        }
    }

    pub async fn submit(&self, request: DbRequest) -> Result<DbReply> {
        let charge = RequestCharge::reserve(&request, &self.pending_bytes)?;
        let (reply, receiver) = oneshot::channel();
        self.sender
            .as_ref()
            .ok_or(Error::Closed)?
            .try_send(Envelope {
                request,
                reply,
                charge,
            })
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => Error::StoreBusy,
                mpsc::TrySendError::Disconnected(_) => Error::Closed,
            })?;
        receiver.await.map_err(|_| Error::Closed)?
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Reader {
    sender: Option<mpsc::SyncSender<ReadJob>>,
    thread: Option<JoinHandle<()>>,
}

enum ReadJob {
    Status {
        now: u64,
        reply: Reply,
    },
    Lookup {
        authorization: Authorization,
        id: String,
        reply: Reply,
    },
    Subscribe {
        request: SnapshotRequest,
        pinned: mpsc::SyncSender<Result<(u64, Weak<Subscriber>)>>,
        registered: mpsc::Receiver<()>,
        reply: Reply,
    },
}

struct SnapshotRequest {
    cursor: Option<Cursor>,
    principal: String,
    global_bytes: Arc<AtomicUsize>,
    materialization: Arc<AtomicUsize>,
    initial_bytes: Arc<AtomicUsize>,
    #[cfg(test)]
    seam: Option<Arc<dyn Fn(SnapshotSeam) + Send + Sync>>,
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum SnapshotSeam {
    BeforePin,
    AfterPin,
    Registered,
    Materialized,
    Released,
}

impl Reader {
    fn open(paths: &Paths) -> Result<Self> {
        let (sender, receiver) = mpsc::sync_channel(1);
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let path = paths.database();
        let thread = thread::Builder::new()
            .name("storage-reader".into())
            .spawn(move || {
                let connection = Connection::open_with_flags(
                    path,
                    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
                )
                .map_err(Error::from)
                .and_then(|connection| {
                    configure(&connection, false)?;
                    Ok(connection)
                });
                match connection {
                    Ok(mut connection) => {
                        if ready_tx.send(Ok(())).is_err() {
                            return;
                        }
                        while let Ok(job) = receiver.recv() {
                            match job {
                                ReadJob::Status { now, reply } => {
                                    let _ = reply.send(
                                        read_status(&mut connection, now).map(DbReply::Status),
                                    );
                                }
                                ReadJob::Lookup {
                                    authorization,
                                    id,
                                    reply,
                                } => {
                                    let _ = reply.send(
                                        lookup_operation(&connection, &authorization, &id)
                                            .map(DbReply::Operation),
                                    );
                                }
                                ReadJob::Subscribe {
                                    request,
                                    pinned,
                                    registered,
                                    reply,
                                } => {
                                    let result =
                                        subscribe(&mut connection, request, &pinned, registered);
                                    let _ = reply.send(result.map(DbReply::Subscription));
                                }
                            }
                        }
                    }
                    Err(error) => {
                        let _ = ready_tx.send(Err(error));
                    }
                }
            })?;
        match ready_rx.recv().map_err(|_| Error::Closed)? {
            Ok(()) => Ok(Self {
                sender: Some(sender),
                thread: Some(thread),
            }),
            Err(error) => {
                let _ = thread.join();
                Err(error)
            }
        }
    }

    fn submit(&self, job: ReadJob) {
        if let Some(sender) = &self.sender
            && let Err(error) = sender.try_send(job)
        {
            let job = match error {
                mpsc::TrySendError::Full(job) | mpsc::TrySendError::Disconnected(job) => job,
            };
            match job {
                ReadJob::Status { reply, .. }
                | ReadJob::Lookup { reply, .. }
                | ReadJob::Subscribe { reply, .. } => {
                    let _ = reply.send(Err(Error::StoreBusy));
                }
            }
        }
    }
}
impl Drop for Reader {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Database {
    connection: Connection,
    paths: Paths,
    clock: Arc<dyn Clock>,
    limits: DecisionLimits,
    readers: Vec<Reader>,
    reader_index: usize,
    subscribers: Vec<Weak<Subscriber>>,
    global_bytes: Arc<AtomicUsize>,
    materialization: Arc<AtomicUsize>,
    initial_bytes: Arc<AtomicUsize>,
    last_checkpoint: Instant,
    last_maintenance: Instant,
    last_checkpoint_bytes: u64,
    checkpoint_blocked: bool,
    _owner: OwnerLock,
    #[cfg(test)]
    fault: Fault,
}

fn configure(connection: &Connection, writable: bool) -> Result<()> {
    connection.busy_timeout(Duration::from_millis(250))?;
    connection.execute_batch("PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF; PRAGMA mmap_size=0; PRAGMA synchronous=FULL;")?;
    #[cfg(target_os = "macos")]
    connection.execute_batch("PRAGMA fullfsync=ON;")?;
    if writable {
        connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA cache_size=-8192; PRAGMA wal_autocheckpoint=0;")?;
    } else {
        connection.execute_batch("PRAGMA query_only=ON; PRAGMA cache_size=-2048;")?;
    }
    Ok(())
}

impl Database {
    fn open(
        paths: Paths,
        host: String,
        clock: Arc<dyn Clock>,
        owner: OwnerLock,
        limits: DecisionLimits,
    ) -> Result<Self> {
        let mut connection = Connection::open_with_flags(
            paths.database(),
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        configure(&connection, true)?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute_batch(SCHEMA)?;
        let existing: Option<(u64, String)> = transaction
            .query_row(
                "SELECT schema_version,host_identity FROM meta WHERE singleton=1",
                [],
                |row| Ok((unsigned(row, 0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((version, identity)) = existing {
            if version != 1 || identity != host {
                return Err(Error::SchemaMismatch);
            }
            update_floor(&transaction, clock.now())?;
        } else {
            transaction.execute(
                "INSERT INTO meta VALUES(1,1,?1,?2,0,0,0,?3,0)",
                params![host, random_hex(16)?, db(clock.now())?],
            )?;
        }
        transaction.commit()?;
        paths.prepare_database()?;
        let readers = vec![Reader::open(&paths)?, Reader::open(&paths)?];
        Ok(Self {
            connection,
            paths,
            clock,
            limits,
            readers,
            reader_index: 0,
            subscribers: Vec::new(),
            global_bytes: Arc::new(AtomicUsize::new(0)),
            materialization: Arc::new(AtomicUsize::new(0)),
            initial_bytes: Arc::new(AtomicUsize::new(0)),
            last_checkpoint: Instant::now(),
            last_maintenance: Instant::now(),
            last_checkpoint_bytes: 0,
            checkpoint_blocked: false,
            _owner: owner,
            #[cfg(test)]
            fault: Fault::None,
        })
    }

    fn run(&mut self, receiver: mpsc::Receiver<Envelope>) {
        loop {
            match receiver.recv_timeout(Duration::from_secs(1)) {
                Ok(envelope) => self.handle(envelope),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => (),
            }
            if self.last_maintenance.elapsed() >= Duration::from_secs(30) {
                let _ = self.maintain();
                self.last_maintenance = Instant::now();
            }
            let _ = self.checkpoint();
        }
        for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
            subscriber.close();
        }
    }

    fn handle(&mut self, envelope: Envelope) {
        let Envelope {
            request,
            reply,
            charge,
        } = envelope;
        drop(charge);
        let reader = &self.readers[self.reader_index];
        self.reader_index = (self.reader_index + 1) % self.readers.len();
        match request {
            DbRequest::ReadStatus => reader.submit(ReadJob::Status {
                now: self.clock.now(),
                reply,
            }),
            DbRequest::LookupOperation {
                authorization,
                operation_id,
            } => reader.submit(ReadJob::Lookup {
                authorization,
                id: operation_id,
                reply,
            }),
            DbRequest::SnapshotAndSubscribe {
                authorization,
                cursor,
            } => {
                self.subscribers
                    .retain(|subscriber| subscriber.strong_count() > 0);
                if self.subscribers.len() >= 32 || self.wal_bytes() >= 32 * 1024 * 1024 {
                    let _ = reply.send(Err(Error::StoreBusy));
                    return;
                }
                let (pinned_tx, pinned_rx) = mpsc::sync_channel(1);
                let (registered_tx, registered_rx) = mpsc::sync_channel(1);
                reader.submit(ReadJob::Subscribe {
                    request: SnapshotRequest {
                        cursor,
                        principal: authorization.principal_key,
                        global_bytes: self.global_bytes.clone(),
                        materialization: self.materialization.clone(),
                        initial_bytes: self.initial_bytes.clone(),
                        #[cfg(test)]
                        seam: None,
                    },
                    pinned: pinned_tx,
                    registered: registered_rx,
                    reply,
                });
                if let Ok(Ok((_, subscriber))) = pinned_rx.recv_timeout(Duration::from_secs(5)) {
                    self.subscribers.push(subscriber);
                    let _ = registered_tx.send(());
                }
            }
            DbRequest::CreateDecision(request) => {
                let result = self
                    .create_decision(request)
                    .map(|receipt| DbReply::Committed(Box::new(receipt)));
                let _ = reply.send(result);
            }
            DbRequest::Maintain => {
                let result = self.maintain().map(|()| DbReply::Maintained);
                let _ = reply.send(result);
            }
            DbRequest::RotateGeneration => {
                let result = self.rotate_generation().map(DbReply::Generation);
                let _ = reply.send(result);
            }
        }
    }

    fn wal_bytes(&self) -> u64 {
        std::fs::metadata(self.paths.wal()).map_or(0, |metadata| metadata.len())
    }

    fn checkpoint(&mut self) -> Result<()> {
        let bytes = self.wal_bytes();
        if bytes >= 32 * 1024 * 1024 {
            for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                subscriber.invalidate();
            }
        }
        if self.last_checkpoint.elapsed() >= Duration::from_secs(30)
            || bytes.saturating_sub(self.last_checkpoint_bytes) >= 4 * 1024 * 1024
            || bytes >= 32 * 1024 * 1024
        {
            let (_, frames, checkpointed): (i64, i64, i64) =
                self.connection
                    .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                    })?;
            self.checkpoint_blocked = frames > checkpointed;
            self.last_checkpoint = Instant::now();
            self.last_checkpoint_bytes = self.wal_bytes();
        }
        Ok(())
    }

    fn create_decision(&mut self, request: CreateDecision) -> Result<CommitReceipt> {
        request.input.validate()?;
        if self.wal_bytes() >= 64 * 1024 * 1024 {
            self.checkpoint()?;
            if self.checkpoint_blocked {
                return Err(Error::StoreBusy);
            }
        }
        let canonical = serde_json::to_vec(&(
            1u8,
            "ask",
            &request.input,
            request.expected_policy_revision,
            request.key.issued_at,
        ))?;
        if canonical.len() > 1024 * 1024 {
            return Err(Error::InvalidRequest("payload"));
        }
        let payload_hash = hash(&canonical);
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (host, generation, policy): (String, String, u64) = transaction.query_row(
            "SELECT host_identity,generation,policy_revision FROM meta WHERE singleton=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, unsigned(row, 2)?)),
        )?;
        let now = update_floor(&transaction, self.clock.now())?;
        if generation != request.generation {
            return Err(Error::IdempotencyConflict("generation"));
        }
        let existing: Option<(String, String, Option<String>)> = transaction.query_row("SELECT principal_key,payload_hash,result FROM operations WHERE request_key=?1 AND generation=?2", params![request.key.random, request.generation], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))).optional()?;
        if let Some((principal, stored_hash, result)) = existing {
            if principal != request.authorization.principal_key || stored_hash != payload_hash {
                return Err(Error::IdempotencyConflict("payload_or_principal"));
            }
            let receipt = result.ok_or(Error::IdempotencyConflict("key_expired"))?;
            let receipt = serde_json::from_str(&receipt)?;
            transaction.commit()?;
            return Ok(receipt);
        }
        request.key.validate(now)?;
        if request.expected_policy_revision != policy
            || request.authorization.policy_revision != policy
        {
            return Err(Error::RevisionChanged);
        }
        let operations: u64 = transaction.query_row(
            "SELECT count(*) FROM operations WHERE generation=?1",
            [&request.generation],
            |row| unsigned(row, 0),
        )?;
        let nonterminal: u64 = transaction.query_row("SELECT count(*) FROM operations WHERE generation=?1 AND (phase NOT IN ('succeeded','failed','cancelled') OR outcome='unknown')", [&request.generation], |row| unsigned(row,0))?;
        if operations >= 180000 || nonterminal >= 1024 {
            return Err(Error::StoreBusy);
        }
        let open: u64 = transaction.query_row(
            "SELECT count(*) FROM decisions WHERE asker_key=?1 AND status='open'",
            [&request.authorization.asker_key],
            |row| unsigned(row, 0),
        )?;
        if open >= u64::from(self.limits.max_open) {
            return Err(Error::AskCap);
        }
        if matches!(request.input.asker, Asker::External { .. }) {
            let external: u64 = transaction.query_row(
                "SELECT count(*) FROM decisions WHERE asker_kind='external' AND status='open'",
                [],
                |row| unsigned(row, 0),
            )?;
            if external >= u64::from(self.limits.max_open_external) {
                return Err(Error::AskCapHost);
            }
        }
        let id = format!("d-{}", random_hex(6)?);
        let operation_id = format!("op-{}", random_hex(16)?);
        let transaction_id = random_hex(16)?;
        let delivery = if matches!(request.input.asker, Asker::Unit { .. }) {
            "pane"
        } else {
            "poll"
        };
        let decision = Decision {
            id: id.clone(),
            host,
            input: request.input,
            status: "open".into(),
            revision: 1,
            created_at: now,
            updated_at: now,
            answer: None,
            answered_at: None,
            answered_by: None,
            delivery: delivery.into(),
            delivered: false,
            delivered_at: None,
            delivered_via: None,
            moving_from_status: None,
            moving_to: None,
        };
        let asker_kind = match decision.input.asker {
            Asker::Unit { .. } => "unit",
            Asker::External { .. } => "external",
            Asker::Core => "core",
        };
        transaction.execute("INSERT INTO decisions(id,host,asker_key,asker_kind,asker,question,recommendation,options,context,status,revision,created_at,updated_at,delivery) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,'open',1,?10,?10,?11)", params![id,decision.host,request.authorization.asker_key,asker_kind,serde_json::to_string(&decision.input.asker)?,decision.input.question,decision.input.recommendation,serde_json::to_string(&decision.input.options)?,decision.input.context,db(now)?,delivery])?;
        let payload = "{\"status\":\"open\"}";
        transaction.execute("INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'decision.created',?2,1,'public',?3,?4)", params![transaction_id,id,payload,db(now)?])?;
        let seq =
            u64::try_from(transaction.last_insert_rowid()).map_err(|_| Error::SchemaMismatch)?;
        let cursor = Cursor { generation, seq };
        let receipt = CommitReceipt {
            operation_id: operation_id.clone(),
            cursor: cursor.clone(),
            result: decision,
        };
        transaction.execute("INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,result,created_at,updated_at,policy_revision) VALUES(?10,?1,?2,?3,?4,?5,?6,'ask','succeeded','confirmed',1,?7,?8,?8,?9)", params![operation_id,request.key.random,db(request.key.issued_at)?,request.authorization.principal_key,payload_hash,canonical,serde_json::to_string(&receipt)?,db(now)?,db(policy)?,request.generation])?;
        transaction.commit()?;
        #[cfg(test)]
        if self.fault == Fault::DropPublish {
            return Err(Error::Closed);
        }
        let event = Arc::new(Event {
            cursor,
            transaction_id,
            kind: "decision.created".into(),
            entity_id: id,
            revision: 1,
            visibility: "public".into(),
            payload: payload.into(),
            created_at: now,
        });
        let event_bytes = serde_json::to_vec(event.as_ref())?.len();
        self.subscribers.retain(|subscriber| {
            if let Some(subscriber) = subscriber.upgrade() {
                subscriber.publish(event.clone(), event_bytes);
                true
            } else {
                false
            }
        });
        Ok(receipt)
    }

    fn rotate_generation(&mut self) -> Result<String> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        update_floor(&transaction, self.clock.now())?;
        let generation = random_hex(16)?;
        transaction.execute("UPDATE meta SET generation=?1,migration_epoch=migration_epoch+1,oldest_retained_seq=0 WHERE singleton=1", [&generation])?;

        transaction.execute("DELETE FROM events", [])?;
        transaction.execute("DELETE FROM sqlite_sequence WHERE name='events'", [])?;
        transaction.commit()?;
        for subscriber in self
            .subscribers
            .drain(..)
            .filter_map(|subscriber| subscriber.upgrade())
        {
            subscriber.invalidate();
        }
        Ok(generation)
    }

    fn maintain(&mut self) -> Result<()> {
        loop {
            let transaction = self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = update_floor(&transaction, self.clock.now())?;
            let (count, bytes): (u64, u64) = transaction.query_row(
                "SELECT count(*),coalesce(sum(length(CAST(payload AS BLOB))),0) FROM events",
                [],
                |row| Ok((unsigned(row, 0)?, unsigned(row, 1)?)),
            )?;
            let mut removed = 0;
            let mut remaining = count;
            let mut remaining_bytes = bytes;
            let candidates: Vec<(u64, u64, u64)> = {
                let mut statement = transaction.prepare("SELECT seq,length(CAST(payload AS BLOB)),created_at FROM events ORDER BY seq LIMIT 1000")?;
                statement
                    .query_map([], |row| {
                        Ok((unsigned(row, 0)?, unsigned(row, 1)?, unsigned(row, 2)?))
                    })?
                    .collect::<std::result::Result<_, _>>()?
            };
            for (seq, size, created) in candidates {
                if remaining <= 100000
                    && remaining_bytes <= 64 * 1024 * 1024
                    && created.saturating_add(7 * 86400) >= now
                {
                    break;
                }
                transaction.execute("DELETE FROM events WHERE seq=?1", [db(seq)?])?;
                removed += 1;
                remaining -= 1;
                remaining_bytes = remaining_bytes.saturating_sub(size);
            }
            if removed > 0 {
                transaction.execute("UPDATE meta SET oldest_retained_seq=coalesce((SELECT min(seq) FROM events),(SELECT seq FROM sqlite_sequence WHERE name='events'),0) WHERE singleton=1", [])?;
            }
            let compacted = transaction.execute("UPDATE operations SET result=NULL,payload=NULL WHERE id IN (SELECT id FROM operations WHERE phase IN ('succeeded','failed','cancelled') AND outcome!='unknown' AND updated_at<?1 AND result IS NOT NULL LIMIT 1000)", [db(now.saturating_sub(7 * 86400))?])?;
            let deleted = transaction.execute("DELETE FROM operations WHERE id IN (SELECT id FROM operations WHERE phase IN ('succeeded','failed','cancelled') AND outcome!='unknown' AND updated_at<?1 LIMIT 1000)", [db(now.saturating_sub(8 * 86400))?])?;
            transaction.commit()?;
            if removed < 1000 && deleted < 1000 && compacted < 1000 {
                break;
            }
        }
        self.checkpoint()
    }
}

fn update_floor(connection: &Connection, wall: u64) -> Result<u64> {
    let floor: u64 = connection.query_row(
        "SELECT clock_floor FROM meta WHERE singleton=1",
        [],
        |row| unsigned(row, 0),
    )?;
    let effective = wall.max(floor);
    connection.execute(
        "UPDATE meta SET clock_floor=?1 WHERE singleton=1",
        [db(effective)?],
    )?;
    Ok(effective)
}

fn cursor(connection: &Connection) -> Result<(Cursor, u64)> {
    let (generation, oldest): (String, u64) = connection.query_row(
        "SELECT generation,oldest_retained_seq FROM meta WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, unsigned(row, 1)?)),
    )?;
    let seq: u64 = connection.query_row(
        "SELECT coalesce((SELECT seq FROM sqlite_sequence WHERE name='events'),0)",
        [],
        |row| unsigned(row, 0),
    )?;
    Ok((Cursor { generation, seq }, oldest))
}

fn read_status(connection: &mut Connection, now: u64) -> Result<Status> {
    let transaction = connection.transaction()?;
    let (host_identity, clock_floor): (String, u64) = transaction.query_row(
        "SELECT host_identity,clock_floor FROM meta WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, unsigned(row, 1)?)),
    )?;
    let (cursor, _) = cursor(&transaction)?;
    let decisions = read_decisions(&transaction, Instant::now(), 16 * 1024 * 1024)?;
    transaction.commit()?;
    Ok(Status {
        host_identity,
        cursor,
        clock_floor,
        clock_lag: now.saturating_add(300) < clock_floor,
        decisions,
    })
}

fn read_decisions(connection: &Connection, start: Instant, limit: usize) -> Result<Vec<Decision>> {
    let mut statement = connection.prepare("SELECT id,host,asker,question,recommendation,options,context,status,revision,created_at,updated_at,answer,answered_at,answered_by,delivery,delivered,delivered_at,delivered_via,moving_from_status,moving_to FROM decisions ORDER BY created_at,id")?;
    let mut rows = statement.query([])?;
    let mut decisions = Vec::new();
    let mut bytes = 0;
    while let Some(row) = rows.next()? {
        let decision = Decision {
            id: row.get(0)?,
            host: row.get(1)?,
            input: DecisionInput {
                asker: serde_json::from_str(&row.get::<_, String>(2)?)?,
                question: row.get(3)?,
                recommendation: row.get(4)?,
                options: serde_json::from_str(&row.get::<_, String>(5)?)?,
                context: row.get(6)?,
            },
            status: row.get(7)?,
            revision: unsigned(row, 8)?,
            created_at: unsigned(row, 9)?,
            updated_at: unsigned(row, 10)?,
            answer: row.get(11)?,
            answered_at: optional_unsigned(row, 12)?,
            answered_by: row.get(13)?,
            delivery: row.get(14)?,
            delivered: row.get(15)?,
            delivered_at: optional_unsigned(row, 16)?,
            delivered_via: row.get(17)?,
            moving_from_status: row.get(18)?,
            moving_to: row.get(19)?,
        };
        bytes += serde_json::to_vec(&decision)?.len();
        if bytes > limit || start.elapsed() > Duration::from_secs(5) {
            return Err(Error::StoreBusy);
        }
        decisions.push(decision);
    }
    Ok(decisions)
}

fn lookup_operation(
    connection: &Connection,
    authorization: &Authorization,
    id: &str,
) -> Result<Operation> {
    let operation = connection.query_row("SELECT id,principal_key,phase,outcome,revision,result,created_at,updated_at FROM operations WHERE id=?1", [id], |row| Ok(Operation { id: row.get(0)?, principal_key: row.get(1)?, phase: row.get(2)?, outcome: row.get(3)?, revision: unsigned(row,4)?, result: row.get(5)?, created_at: unsigned(row,6)?, updated_at: unsigned(row,7)? })).optional()?.ok_or(Error::NotFound)?;
    if !authorization.may_inspect(&operation.principal_key) {
        return Err(Error::Refused);
    }
    Ok(operation)
}

fn subscribe(
    connection: &mut Connection,
    request: SnapshotRequest,
    pinned: &mpsc::SyncSender<Result<(u64, Weak<Subscriber>)>>,
    registered: mpsc::Receiver<()>,
) -> Result<Subscription> {
    let SnapshotRequest {
        cursor: requested,
        principal,
        global_bytes,
        materialization,
        initial_bytes,
        #[cfg(test)]
        seam,
    } = request;
    let start = Instant::now();
    if materialization
        .compare_exchange(
            0,
            1,
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Relaxed,
        )
        .is_err()
    {
        return Err(Error::StoreBusy);
    }
    let _guard = MaterializationGuard(materialization);
    #[cfg(test)]
    if let Some(hook) = &seam {
        hook(SnapshotSeam::BeforePin);
    }
    let transaction = connection.transaction()?;
    let (head, oldest) = cursor(&transaction)?;
    let mut subscription =
        Subscription::new(principal.clone(), head.seq, global_bytes, initial_bytes);
    pinned
        .send(Ok((head.seq, subscription.weak())))
        .map_err(|_| Error::Closed)?;
    #[cfg(test)]
    if let Some(hook) = &seam {
        hook(SnapshotSeam::AfterPin);
    }
    registered
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| Error::Closed)?;
    #[cfg(test)]
    if let Some(hook) = &seam {
        hook(SnapshotSeam::Registered);
    }
    if let Some(cursor) = requested {
        if cursor.generation != head.generation || cursor.seq > head.seq || cursor.seq < oldest {
            subscription.resync();
            return Ok(subscription);
        }
        let mut statement = transaction.prepare("SELECT seq,transaction_id,kind,entity_id,revision,visibility,payload,created_at FROM events WHERE seq>?1 AND seq<=?2 ORDER BY seq")?;
        let mut rows = statement.query(params![db(cursor.seq)?, db(head.seq)?])?;
        let mut bytes = 0;
        while let Some(row) = rows.next()? {
            let event = Event {
                cursor: Cursor {
                    generation: head.generation.clone(),
                    seq: unsigned(row, 0)?,
                },
                transaction_id: row.get(1)?,
                kind: row.get(2)?,
                entity_id: row.get(3)?,
                revision: unsigned(row, 4)?,
                visibility: row.get(5)?,
                payload: row.get(6)?,
                created_at: unsigned(row, 7)?,
            };
            bytes += serde_json::to_vec(&event)?.len();
            if bytes > 16 * 1024 * 1024 || start.elapsed() > Duration::from_secs(5) {
                subscription.resync();
                return Ok(subscription);
            }
            if !subscription.push_initial(
                if event.visibility == "public" || event.visibility == principal {
                    Frame::Event(Arc::new(event))
                } else {
                    Frame::Checkpoint(event.cursor)
                },
            )? {
                return Ok(subscription);
            }
        }
        subscription.push_initial(Frame::CaughtUp(head))?;
    } else {
        if !subscription.push_initial(Frame::SnapshotBegin(head.clone()))? {
            return Ok(subscription);
        }
        match read_decisions(&transaction, start, subscription.remaining_initial()) {
            Ok(decisions) => {
                let mut chunk = Vec::new();
                let mut bytes = 0;
                for decision in decisions {
                    let size = serde_json::to_vec(&decision)?.len();
                    if bytes + size > 256 * 1024 && !chunk.is_empty() {
                        if !subscription
                            .push_initial(Frame::SnapshotChunk(std::mem::take(&mut chunk)))?
                        {
                            return Ok(subscription);
                        }
                        bytes = 0;
                    }
                    bytes += size;
                    chunk.push(decision);
                }
                if !chunk.is_empty() && !subscription.push_initial(Frame::SnapshotChunk(chunk))? {
                    return Ok(subscription);
                }
                subscription.push_initial(Frame::SnapshotEnd(head))?;
            }
            Err(Error::StoreBusy) => subscription.resync(),
            Err(error) => return Err(error),
        }
    }
    #[cfg(test)]
    if let Some(hook) = &seam {
        hook(SnapshotSeam::Materialized);
    }
    transaction.commit()?;
    #[cfg(test)]
    if let Some(hook) = &seam {
        hook(SnapshotSeam::Released);
    }
    Ok(subscription)
}

struct MaterializationGuard(Arc<AtomicUsize>);
impl Drop for MaterializationGuard {
    fn drop(&mut self) {
        self.0.store(0, std::sync::atomic::Ordering::Release);
    }
}

fn db(value: u64) -> rusqlite::Result<i64> {
    i64::try_from(value).map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
}

fn unsigned(row: &rusqlite::Row<'_>, column: usize) -> rusqlite::Result<u64> {
    let value: i64 = row.get(column)?;
    u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(column, value))
}

fn optional_unsigned(row: &rusqlite::Row<'_>, column: usize) -> rusqlite::Result<Option<u64>> {
    let value: Option<i64> = row.get(column)?;
    value
        .map(|value| {
            u64::try_from(value)
                .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(column, value))
        })
        .transpose()
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta(singleton INTEGER PRIMARY KEY CHECK(singleton=1),schema_version INTEGER NOT NULL,host_identity TEXT NOT NULL,generation TEXT NOT NULL,migration_epoch INTEGER NOT NULL,oldest_retained_seq INTEGER NOT NULL,rust_accepted INTEGER NOT NULL,clock_floor INTEGER NOT NULL,policy_revision INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS decisions(id TEXT PRIMARY KEY,host TEXT NOT NULL,asker_key TEXT NOT NULL,asker_kind TEXT NOT NULL,asker TEXT NOT NULL,question TEXT NOT NULL,recommendation TEXT NOT NULL,options TEXT NOT NULL,context TEXT NOT NULL,status TEXT NOT NULL,revision INTEGER NOT NULL,created_at INTEGER NOT NULL,updated_at INTEGER NOT NULL,answer TEXT,answered_at INTEGER,answered_by TEXT,delivery TEXT NOT NULL,delivered INTEGER NOT NULL DEFAULT 0,delivered_at INTEGER,delivered_via TEXT,moving_from_status TEXT,moving_to TEXT);
CREATE INDEX IF NOT EXISTS decisions_asker ON decisions(asker_key,status);
CREATE TABLE IF NOT EXISTS operations(generation TEXT NOT NULL,id TEXT PRIMARY KEY,request_key TEXT NOT NULL,issued_at INTEGER NOT NULL,principal_key TEXT NOT NULL,payload_hash TEXT NOT NULL,payload BLOB,kind TEXT NOT NULL,phase TEXT NOT NULL,outcome TEXT NOT NULL,revision INTEGER NOT NULL,result TEXT,created_at INTEGER NOT NULL,updated_at INTEGER NOT NULL,deadline INTEGER,policy_revision INTEGER NOT NULL,UNIQUE(generation,request_key));
CREATE INDEX IF NOT EXISTS operations_retention ON operations(updated_at);
CREATE TABLE IF NOT EXISTS events(seq INTEGER PRIMARY KEY AUTOINCREMENT,transaction_id TEXT NOT NULL,kind TEXT NOT NULL,entity_id TEXT NOT NULL,revision INTEGER NOT NULL,visibility TEXT NOT NULL,payload TEXT NOT NULL CHECK(length(CAST(payload AS BLOB))<=16384),created_at INTEGER NOT NULL);
";

#[cfg(test)]
#[derive(PartialEq, Eq)]
enum Fault {
    None,
    DropPublish,
}

#[cfg(test)]
mod tests;
