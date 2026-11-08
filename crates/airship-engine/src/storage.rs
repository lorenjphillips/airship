pub mod canary;
mod deadline;
mod migration;
use crate::decisions::{Asker, CreateDecision, Decision, DecisionInput, DecisionLimits};
use crate::events::{Cursor, Event, Frame, Subscriber, Subscription};
use crate::operations::{Authorization, Operation, hash, random_hex};
use crate::paths::{OwnerLock, Paths};
use deadline::{Deadline, Watchdog};
pub(crate) use migration::*;
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::os::unix::fs::MetadataExt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak, mpsc};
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
    DeliveryCode(&'static str),
    AskCap,
    AskCapHost,
    IdempotencyConflict(&'static str),
    RevisionChanged,
    StoreBusy,
    SchemaMismatch,
    MigrationRequired,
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

#[derive(Clone, Debug)]
pub struct ServiceStop {
    pub authorization: Authorization,
    pub generation: String,
    pub key: crate::operations::RequestKey,
    pub dry_run: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopReceipt {
    pub operation_id: String,
    pub cursor: Cursor,
    pub command: String,
    pub result: serde_json::Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OperationState {
    Unknown,
    Running,
    All,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchRoot {
    pub launch_id: String,
    pub unit_id: String,
    pub pid: u32,
    pub native_start: String,
    pub boot_id: String,
    pub uid: u32,
    pub gid: u32,
    pub capabilities: Option<std::collections::BTreeSet<String>>,
    pub oneshot: bool,
    pub read_only: bool,
    pub created_at: u64,
}

impl LaunchRoot {
    pub fn from_managed(root: &crate::identity::ManagedRoot, gid: u32, created_at: u64) -> Self {
        use crate::identity::NativeStartIdentity;
        let native_start = match root.process.start {
            NativeStartIdentity::LinuxTicks(ticks) => format!("ticks:{ticks}"),
            NativeStartIdentity::MacOs {
                seconds,
                microseconds,
            } => format!("time:{seconds}:{microseconds}"),
        };
        Self {
            launch_id: root.launch_id.clone(),
            unit_id: root.unit_id.clone(),
            pid: root.process.pid,
            native_start,
            boot_id: root.process.boot_id.clone(),
            uid: root.process.uid,
            gid,
            capabilities: root.restrictions.capabilities.clone(),
            oneshot: root.restrictions.oneshot,
            read_only: root.restrictions.read_only,
            created_at,
        }
    }

    pub fn managed(&self) -> Result<crate::identity::ManagedRoot> {
        use crate::identity::{ManagedRoot, NativeStartIdentity, ProcessIdentity, Restrictions};
        let parts: Vec<_> = self.native_start.split(':').collect();
        let invalid = || Error::InvalidRequest("native_start");
        let start = match parts.as_slice() {
            ["ticks", ticks] => {
                NativeStartIdentity::LinuxTicks(ticks.parse().map_err(|_| invalid())?)
            }
            ["time", seconds, microseconds] => {
                let microseconds: u64 = microseconds.parse().map_err(|_| invalid())?;
                if microseconds >= 1_000_000 {
                    return Err(invalid());
                }
                NativeStartIdentity::MacOs {
                    seconds: seconds.parse().map_err(|_| invalid())?,
                    microseconds,
                }
            }
            _ => return Err(invalid()),
        };
        Ok(ManagedRoot {
            process: ProcessIdentity {
                pid: self.pid,
                start,
                boot_id: self.boot_id.clone(),
                uid: self.uid,
            },
            unit_id: self.unit_id.clone(),
            launch_id: self.launch_id.clone(),
            restrictions: Restrictions {
                capabilities: self.capabilities.clone(),
                oneshot: self.oneshot,
                read_only: self.read_only,
            },
            known_descendants: Vec::new(),
        })
    }
}

fn register_launch_root(connection: &mut Connection, mut root: LaunchRoot, now: u64) -> Result<()> {
    for value in [&root.launch_id, &root.unit_id] {
        if value.is_empty()
            || value.len() > 128
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        {
            return Err(Error::InvalidRequest("launch_root"));
        }
    }
    if root.pid == 0
        || root.pid > i32::MAX as u32
        || root.boot_id.is_empty()
        || root.boot_id.len() > 128
        || root
            .capabilities
            .as_ref()
            .is_some_and(|caps| caps.len() > 64 || caps.iter().any(|cap| cap.len() > 128))
    {
        return Err(Error::InvalidRequest("launch_root"));
    }
    root.managed()?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (count, bytes): (u64, u64) = transaction.query_row("SELECT count(*),coalesce(sum(length(launch_id)+length(unit_id)+length(native_start)+length(boot_id)+length(restrictions)+128),0) FROM launch_roots", [], |row| {
        Ok((unsigned(row, 0)?, unsigned(row, 1)?))
    })?;
    if count >= 10000 || bytes.saturating_add(serde_json::to_vec(&root)?.len() as u64) > 1024 * 1024
    {
        return Err(Error::StoreBusy);
    }
    root.created_at = update_floor(&transaction, now)?;
    transaction.execute(
        "INSERT INTO launch_roots VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![
            root.launch_id,
            root.unit_id,
            root.pid,
            root.native_start,
            root.boot_id,
            root.uid,
            root.gid,
            serde_json::to_string(&(root.capabilities, root.oneshot, root.read_only))?,
            db(root.created_at)?
        ],
    )?;
    transaction.commit()?;
    Ok(())
}

pub fn read_launch_roots(home: &std::path::Path, uid: u32) -> Result<Vec<LaunchRoot>> {
    use std::os::unix::fs::MetadataExt;
    for path in [home.to_owned(), home.join("state"), home.join("run")] {
        match std::fs::symlink_metadata(&path) {
            Ok(metadata)
                if metadata.is_dir()
                    && !metadata.file_type().is_symlink()
                    && metadata.uid() == uid => {}
            Ok(_) => return Err(crate::paths::Error::InvalidPath.into()),
            Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => {}
            Err(failure) => return Err(failure.into()),
        }
    }
    let database = home.join("state/control.sqlite3");
    let mut exists = false;
    for path in [
        database.clone(),
        home.join("state/control.sqlite3-wal"),
        home.join("state/control.sqlite3-shm"),
    ] {
        match std::fs::symlink_metadata(&path) {
            Ok(metadata)
                if metadata.is_file()
                    && !metadata.file_type().is_symlink()
                    && metadata.uid() == uid
                    && metadata.nlink() == 1 =>
            {
                exists |= path == database;
            }
            Ok(_) => return Err(crate::paths::Error::InvalidPath.into()),
            Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => {}
            Err(failure) => return Err(failure.into()),
        }
    }
    if !exists {
        return Ok(Vec::new());
    }
    let (connection, _idle) = identity_reader(home, &database)?;
    let exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='launch_roots')",
        [],
        |row| row.get(0),
    )?;
    if exists {
        load_launch_roots(&connection)
    } else {
        Ok(Vec::new())
    }
}

fn identity_reader(
    home: &std::path::Path,
    database: &std::path::Path,
) -> Result<(Connection, Option<std::fs::File>)> {
    let directory = std::fs::File::open(home)?;
    let idle = match directory.try_lock_shared() {
        Ok(()) => Some(directory),
        Err(std::fs::TryLockError::WouldBlock) => None,
        Err(std::fs::TryLockError::Error(failure)) => return Err(failure.into()),
    };
    let mut uri = String::from("file:");
    for byte in database.as_os_str().as_encoded_bytes() {
        use std::fmt::Write;
        write!(&mut uri, "%{byte:02X}").map_err(|_| Error::InvalidRequest("home"))?;
    }
    let checkpointed = match std::fs::metadata(home.join("state/control.sqlite3-wal")) {
        Ok(metadata) => metadata.len() == 0,
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => true,
        Err(failure) => return Err(failure.into()),
    };
    uri.push_str(if idle.is_some() && checkpointed {
        "?mode=ro&immutable=1"
    } else {
        "?mode=ro&readonly_shm=1"
    });
    let connection = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI,
    )?;
    connection.busy_timeout(Duration::ZERO)?;
    Ok((connection, idle))
}

pub(crate) fn load_launch_roots(connection: &Connection) -> Result<Vec<LaunchRoot>> {
    let mut statement = connection.prepare("SELECT launch_id,unit_id,pid,native_start,boot_id,uid,gid,restrictions,created_at FROM launch_roots ORDER BY launch_id LIMIT 10001")?;
    let mut rows = statement.query([])?;
    let mut roots = Vec::new();
    let mut bytes = 0;
    while let Some(row) = rows.next()? {
        let restrictions: String = row.get(7)?;
        let (capabilities, oneshot, read_only) = serde_json::from_str(&restrictions)?;
        let root = LaunchRoot {
            launch_id: row.get(0)?,
            unit_id: row.get(1)?,
            pid: row.get(2)?,
            native_start: row.get(3)?,
            boot_id: row.get(4)?,
            uid: row.get(5)?,
            gid: row.get(6)?,
            capabilities,
            oneshot,
            read_only,
            created_at: unsigned(row, 8)?,
        };
        bytes += serde_json::to_vec(&root)?.len();
        if roots.len() >= 10000 || bytes > 1024 * 1024 {
            return Err(Error::StoreBusy);
        }
        root.managed()?;
        roots.push(root);
    }
    Ok(roots)
}

fn list_operations(
    connection: &Connection,
    authorization: &Authorization,
    state: OperationState,
    unit: Option<&str>,
) -> Result<Vec<Operation>> {
    use crate::operations::InspectionScope;
    let prefix = match &authorization.inspect {
        InspectionScope::Unverified => return Err(Error::Refused),
        InspectionScope::Operator => String::new(),
        InspectionScope::External => "external:".into(),
        InspectionScope::Unit(unit) => format!("unit:{unit}:"),
    };
    let narrowing = unit.map(|unit| format!("unit:{unit}:")).unwrap_or_default();
    let state = match state {
        OperationState::Unknown => "unknown",
        OperationState::Running => "running",
        OperationState::All => "all",
    };
    let mut statement = connection.prepare("SELECT id,principal_key,phase,outcome,revision,result,created_at,updated_at,policy_revision FROM operations WHERE substr(principal_key,1,length(?1))=?1 AND substr(principal_key,1,length(?2))=?2 AND (?3='all' OR (?3='unknown' AND outcome='unknown') OR (?3='running' AND phase IN ('accepted','running','waiting'))) ORDER BY created_at DESC,id DESC LIMIT 1000")?;
    let mut operations = Vec::new();
    let mut bytes = 0;
    for row in statement.query_map(params![prefix, narrowing, state], |row| {
        Ok(Operation {
            id: row.get(0)?,
            principal_key: row.get(1)?,
            phase: row.get(2)?,
            outcome: row.get(3)?,
            revision: unsigned(row, 4)?,
            result: row.get(5)?,
            created_at: unsigned(row, 6)?,
            updated_at: unsigned(row, 7)?,
            policy_revision: unsigned(row, 8)?,
        })
    })? {
        let operation = row?;
        bytes += serde_json::to_vec(&operation)?.len();
        if bytes > 512 * 1024 {
            return Err(Error::StoreBusy);
        }
        operations.push(operation);
    }
    Ok(operations)
}

pub enum DbRequest {
    Canary(canary::Request),
    Server(crate::server::Request),
    Repos(crate::repos::Request),
    HostProposalFailure(crate::doctor::proposals::Failure),
    HostProposalPrepare(crate::doctor::proposals::Prepare),
    SignIn(crate::runtimes::signin::Request),
    RuntimeCache(crate::runtimes::roster::CacheRequest),
    Providers(crate::runtimes::providers::Request),
    Install(crate::install::Request),
    Uninstall(crate::install::uninstall::Request),
    UninstallHandoff,
    Secrets(crate::secrets::Request),
    ConfigWrite(crate::config::write::Request),
    ConfigControl(crate::config::control::Request),
    HostApply(crate::config::host_apply::Request),
    Moves(crate::moves::Request),
    Delivery(crate::delivery::Request),
    Transport(crate::transport::inventory::Request),
    Framework(crate::framework::jobs::Request),
    Notifications(crate::notifications::Request),
    Observations(crate::observations::Request),
    Units(crate::units::Request),
    UnitsRevision,
    UnitsAudit,
    Sessions(crate::sessions::Request),
    ReadStatus,
    ListOperations {
        authorization: Authorization,
        state: OperationState,
        unit: Option<String>,
    },
    RegisterLaunchRoot(LaunchRoot),
    LoadLaunchRoots,
    ServiceStop(ServiceStop),
    CreateDecision(CreateDecision),
    ValidateDecision(CreateDecision),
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
    Canary(canary::Run),
    Server(std::result::Result<serde_json::Value, airship_protocol::public::ErrorRecord>),
    Repos(serde_json::Value),
    SignIn(
        std::result::Result<crate::runtimes::signin::Reply, airship_protocol::public::ErrorRecord>,
    ),
    RuntimeCache(Option<serde_json::Value>),
    Providers(
        std::result::Result<
            crate::runtimes::providers::Reply,
            airship_protocol::public::ErrorRecord,
        >,
    ),
    Uninstalled(
        std::result::Result<
            (serde_json::Value, Option<crate::install::uninstall::Plan>),
            airship_protocol::public::ErrorRecord,
        >,
    ),
    Installed(std::result::Result<serde_json::Value, airship_protocol::public::ErrorRecord>),
    Secrets(serde_json::Value),
    ConfigControlled(serde_json::Value),
    HostApplied(std::result::Result<serde_json::Value, airship_protocol::public::ErrorRecord>),
    ConfigWritten(std::result::Result<serde_json::Value, airship_protocol::public::ErrorRecord>),
    Moves(crate::moves::Reply),
    Delivery(crate::delivery::Reply),
    Transport(crate::transport::inventory::Reply),
    Framework(crate::framework::jobs::Reply),
    Notifications(crate::notifications::Reply),
    Observations(crate::observations::Reply),
    Units(crate::units::Reply),
    UnitsRevision(u64),
    UnitsAudit(Option<Box<crate::units::Snapshot>>),
    Sessions(serde_json::Value),
    Status(Status),
    Operations(Vec<Operation>),
    LaunchRoots(Vec<LaunchRoot>),
    LaunchRootRegistered,
    Committed(Box<CommitReceipt>),
    DecisionValidated,
    ServiceStopped {
        receipt: Option<StopReceipt>,
        shutdown: bool,
    },
    Operation(Operation),
    Subscription(Subscription),
    Maintained,
    Generation(String),
}

struct Response {
    result: Result<DbReply>,
    _charge: Option<ByteCharge>,
}
struct Reply(oneshot::Sender<Response>);
impl Reply {
    fn send(self, result: Result<DbReply>) {
        let _ = self.0.send(Response {
            result,
            _charge: None,
        });
    }
    fn status(self, result: Result<(Status, ByteCharge)>) {
        let response = match result {
            Ok((status, charge)) => Response {
                result: Ok(DbReply::Status(status)),
                _charge: Some(charge),
            },
            Err(error) => Response {
                result: Err(error),
                _charge: None,
            },
        };
        let _ = self.0.send(response);
    }
}

struct ByteCharge {
    bytes: usize,
    budget: Arc<AtomicUsize>,
}
impl ByteCharge {
    fn remaining(budget: Arc<AtomicUsize>) -> Result<Self> {
        let previous = budget
            .try_update(Ordering::AcqRel, Ordering::Relaxed, |bytes| {
                (bytes < 16 * 1024 * 1024).then_some(16 * 1024 * 1024)
            })
            .map_err(|_| Error::StoreBusy)?;
        Ok(Self {
            bytes: 16 * 1024 * 1024 - previous,
            budget,
        })
    }
    fn shrink(&mut self, bytes: usize) {
        self.budget.fetch_sub(self.bytes - bytes, Ordering::AcqRel);
        self.bytes = bytes;
    }
}
impl Drop for ByteCharge {
    fn drop(&mut self) {
        self.budget.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}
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
                DbRequest::Canary(request) => request.bytes()?,
                DbRequest::Server(request) => request.bytes()?,
                DbRequest::Repos(request) => request.bytes()?,
                DbRequest::SignIn(request) => crate::runtimes::signin::bytes(request)?,
                DbRequest::RuntimeCache(request) => crate::runtimes::roster::cache_bytes(request)?,
                DbRequest::Providers(request) => crate::runtimes::providers::bytes(request)?,
                DbRequest::Install(request) => request.bytes()?,
                DbRequest::Uninstall(request) => request.authorization.principal_key.len() + 1024,
                DbRequest::Secrets(request) => crate::secrets::bytes(request)?,
                DbRequest::HostProposalFailure(request) => request.bytes()?,
                DbRequest::HostProposalPrepare(request) => request.bytes()?,
                DbRequest::Moves(request) => request.bytes()?,
                DbRequest::Delivery(request) => request.bytes()?,
                DbRequest::Transport(request) => request.bytes()?,
                DbRequest::Framework(request) => request.bytes()?,
                DbRequest::ConfigWrite(request) => crate::config::write::bytes(request)?,
                DbRequest::ConfigControl(request) => request.bytes(),
                DbRequest::HostApply(request) => request.bytes()?,
                DbRequest::Units(request) => request.bytes()?,
                DbRequest::Notifications(request) => request.bytes()?,
                DbRequest::Observations(request) => request.bytes()?,
                DbRequest::Sessions(request) => request.bytes()?,
                DbRequest::CreateDecision(request) | DbRequest::ValidateDecision(request) => {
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
                DbRequest::ServiceStop(request) => {
                    request.generation.len()
                        + request.key.random.len()
                        + authorization_bytes(&request.authorization)
                }
                DbRequest::ListOperations {
                    authorization,
                    unit,
                    ..
                } => authorization_bytes(authorization) + unit.as_ref().map_or(0, String::len),
                DbRequest::RegisterLaunchRoot(root) => serde_json::to_vec(root)?.len(),
                DbRequest::LoadLaunchRoots => 0,
                DbRequest::ReadStatus
                | DbRequest::UnitsRevision
                | DbRequest::UnitsAudit
                | DbRequest::Maintain
                | DbRequest::RotateGeneration
                | DbRequest::UninstallHandoff => 0,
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
    completed_revision: Arc<Mutex<Option<u64>>>,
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
        let uid = std::fs::metadata(paths.home())?.uid();
        let selected = crate::migrate::selector::admission(paths.home(), uid)?;
        if selected.is_some() && !migration_accepted(paths.home(), uid, selected.as_ref())? {
            return Err(Error::MigrationRequired);
        }
        paths.prepare_database()?;
        let (sender, receiver) = mpsc::sync_channel(128);
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let completed_revision = Arc::new(Mutex::new(None));
        let published_revision = completed_revision.clone();
        let thread =
            thread::Builder::new().name("storage-writer".into()).spawn(
                move || match Database::open(paths, host_identity, clock, owner, limits) {
                    Ok(mut database) => {
                        if ready_tx.send(Ok(())).is_ok() {
                            database.run(receiver, published_revision);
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
                completed_revision,
            }),
            Err(error) => {
                let _ = thread.join();
                Err(error)
            }
        }
    }

    pub fn completed_revision(&self) -> Option<u64> {
        self.completed_revision
            .lock()
            .ok()
            .and_then(|revision| *revision)
    }

    pub fn submit_blocking(&self, request: DbRequest) -> Result<DbReply> {
        let charge = RequestCharge::reserve(&request, &self.pending_bytes)?;
        let (reply, receiver) = oneshot::channel();
        self.sender
            .as_ref()
            .ok_or(Error::Closed)?
            .try_send(Envelope {
                request,
                reply: Reply(reply),
                charge,
            })
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => Error::StoreBusy,
                mpsc::TrySendError::Disconnected(_) => Error::Closed,
            })?;
        receiver.blocking_recv().map_err(|_| Error::Closed)?.result
    }

    pub async fn submit(&self, request: DbRequest) -> Result<DbReply> {
        let charge = RequestCharge::reserve(&request, &self.pending_bytes)?;
        let (reply, receiver) = oneshot::channel();
        self.sender
            .as_ref()
            .ok_or(Error::Closed)?
            .try_send(Envelope {
                request,
                reply: Reply(reply),
                charge,
            })
            .map_err(|error| match error {
                mpsc::TrySendError::Full(_) => Error::StoreBusy,
                mpsc::TrySendError::Disconnected(_) => Error::Closed,
            })?;
        receiver.await.map_err(|_| Error::Closed)?.result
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
    deadline: Arc<Deadline>,
    sender: Option<mpsc::SyncSender<ReadJob>>,
    thread: Option<JoinHandle<()>>,
}

enum ReadJob {
    #[cfg(test)]
    Stall {
        empty: bool,
        pinned: mpsc::SyncSender<()>,
        reply: Reply,
    },
    Status {
        now: u64,
        materialization: Arc<Materialization>,
        initial_bytes: Arc<AtomicUsize>,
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
    materialization: Arc<Materialization>,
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
                        let deadline = Deadline::new(&connection);
                        if ready_tx.send(Ok(deadline.clone())).is_err() {
                            return;
                        }
                        let mut unit_view = None;
                        while let Ok(job) = receiver.recv() {
                            match job {
                                #[cfg(test)]
                                ReadJob::Stall { empty, pinned, reply } => {
                                    let result = (|| {
                                        let guard = deadline.begin()?;
                                        let transaction = connection.transaction()?;
                                        cursor(&transaction)?;
                                        pinned.send(()).map_err(|_| Error::Closed)?;
                                        let query = if empty {
                                            "WITH RECURSIVE work(n) AS (VALUES(0) UNION ALL SELECT n+1 FROM work WHERE n<1000000000) SELECT n FROM work WHERE n<0"
                                        } else {
                                            "WITH RECURSIVE work(n) AS (VALUES(0) UNION ALL SELECT n+1 FROM work WHERE n<1000000000) SELECT sum(n) FROM work"
                                        };
                                        let result = transaction.query_row(query, [], |row| row.get::<_, i64>(0)).optional().map_err(Error::from);
                                        guard.finish(result)?;
                                        Ok(DbReply::Maintained)
                                    })();
                                    reply.send(result);
                                }
                                ReadJob::Status {
                                    now,
                                    materialization,
                                    initial_bytes,
                                    reply,
                                } => {
                                    if !reply.0.is_closed() {
                                        reply.status((|| {
                                            let _guard =
                                                MaterializationGuard::acquire(materialization)?;
                                            let deadline = deadline.begin()?;
                                            let mut charge = ByteCharge::remaining(initial_bytes)?;
                                            let status = deadline.finish(read_status_bounded(
                                                &mut connection,
                                                now,
                                                charge.bytes,
                                            ))?;
                                            let bytes = serde_json::to_vec(&status)?.len();
                                            if bytes > charge.bytes {
                                                return Err(Error::StoreBusy);
                                            }
                                            charge.shrink(bytes);
                                            Ok((status, charge))
                                        })());
                                    }
                                }
                                ReadJob::Lookup {
                                    authorization,
                                    id,
                                    reply,
                                } => {
                                    reply.send(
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
                                    let result = (|| {
                                        let guard = deadline.begin()?;
                                        guard.finish(subscribe(
                                            &mut connection,
                                            request,
                                            &pinned,
                                            registered,
                                            &mut unit_view,
                                        ))
                                    })();
                                    reply.send(result.map(DbReply::Subscription));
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
            Ok(deadline) => Ok(Self {
                deadline,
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
                #[cfg(test)]
                ReadJob::Stall { reply, .. } => {
                    reply.send(Err(Error::StoreBusy));
                }
                ReadJob::Status { reply, .. }
                | ReadJob::Lookup { reply, .. }
                | ReadJob::Subscribe { reply, .. } => {
                    reply.send(Err(Error::StoreBusy));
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
    transport: Option<crate::transport::inventory::Context>,
    connection: Connection,
    paths: Paths,
    clock: Arc<dyn Clock>,
    limits: DecisionLimits,
    readers: Vec<Reader>,
    _watchdog: Watchdog,
    reader_index: usize,
    subscribers: Vec<Weak<Subscriber>>,
    global_bytes: Arc<AtomicUsize>,
    materialization: Arc<Materialization>,
    initial_bytes: Arc<AtomicUsize>,
    last_maintenance: Instant,
    outstanding_wal_bytes: u64,
    checkpoint_wal_bytes: u64,
    last_checkpoint: u64,
    wal_frame_bytes: u64,
    #[cfg(test)]
    checkpoint_count: usize,
    uncertain_commit: Option<(String, String)>,
    unit_snapshot: Option<(u64, crate::units::Snapshot)>,
    observation_commits: crate::observations::store::CommitCache,
    rename_pending: bool,
    uninstall_pending: bool,
    release_owner: bool,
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

pub(crate) fn initialize_schema(connection: &Connection) -> Result<()> {
    connection.execute_batch(SCHEMA)?;
    connection.execute_batch(canary::SCHEMA)?;
    connection.execute_batch(crate::units::store::SCHEMA)?;
    connection.execute_batch(crate::notifications::SCHEMA)?;
    connection.execute_batch(crate::units::move_hooks::SCHEMA)?;
    connection.execute_batch(crate::config::write::SCHEMA)?;
    connection.execute_batch(crate::config::host_apply::SCHEMA)?;
    connection.execute_batch(crate::config::permissions::SCHEMA)?;
    connection.execute_batch(crate::config::identity::SCHEMA)?;
    connection.execute_batch(crate::runtimes::providers::SCHEMA)?;
    connection.execute_batch(crate::runtimes::roster::CACHE_SCHEMA)?;
    connection.execute_batch(crate::runtimes::signin::SCHEMA)?;
    connection.execute_batch(crate::server::SCHEMA)?;
    connection.execute_batch(crate::repos::SCHEMA)?;
    connection.execute_batch(crate::install::SCHEMA)?;
    connection.execute_batch(crate::install::uninstall::SCHEMA)?;
    connection.execute_batch(crate::moves::store::SCHEMA)?;
    connection.execute_batch(crate::framework::jobs::SCHEMA)?;
    connection.execute_batch(crate::observations::store::SCHEMA)?;
    connection.execute_batch(crate::sessions::SCHEMA)?;
    connection.execute_batch(crate::delivery::store::SCHEMA)?;
    connection.execute_batch(crate::transport::inventory::SCHEMA)?;
    connection.execute_batch(crate::transport::rename::SCHEMA)?;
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
        owner.validate()?;
        paths.prepare_database()?;
        let mut connection = Connection::open_with_flags(
            paths.database(),
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        owner.validate()?;
        let uid = std::fs::metadata(paths.home())?.uid();
        let selector = crate::migrate::selector::load(paths.home(), uid)?;
        if let Some(selector) = &selector {
            let selected: (String, u64, bool) = connection.query_row(
                "SELECT generation,migration_epoch,rust_accepted FROM meta WHERE singleton=1",
                [],
                |row| Ok((row.get(0)?, unsigned(row, 1)?, row.get(2)?)),
            )?;
            if selector.engine != "rust"
                || selected != (selector.generation.clone(), selector.migration_epoch, true)
            {
                return Err(Error::MigrationRequired);
            }
        }
        configure(&connection, true)?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        initialize_schema(&transaction)?;
        let existing: Option<(u64, String)> = transaction
            .query_row(
                "SELECT schema_version,host_identity FROM meta WHERE singleton=1",
                [],
                |row| Ok((unsigned(row, 0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((version, identity)) = existing {
            if !(1..=2).contains(&version)
                || (identity != host
                    && !crate::install::recovery_identity(&transaction, &identity, &host)?)
            {
                return Err(Error::SchemaMismatch);
            }
            transaction.execute("UPDATE meta SET schema_version=2 WHERE singleton=1", [])?;
            update_floor(&transaction, clock.now())?;
        } else {
            transaction.execute(
                "INSERT INTO meta VALUES(1,2,?1,?2,0,0,1,?3,0)",
                params![host, random_hex(16)?, db(clock.now())?],
            )?;
        }
        transaction.commit()?;
        if selector.is_none() {
            let generation: String = connection.query_row(
                "SELECT generation FROM meta WHERE singleton=1",
                [],
                |row| row.get(0),
            )?;
            crate::migrate::selector::save(
                paths.home(),
                &crate::migrate::selector::Selector {
                    format: 1,
                    home_identity: crate::migrate::selector::home_identity(paths.home())?,
                    engine: "rust".into(),
                    migration_epoch: 0,
                    generation,
                },
            )?;
        }
        let uninstall_pending = crate::install::uninstall::pending(paths.home())?;
        if !uninstall_pending {
            crate::config::write::recover(&mut connection, &paths, &owner, clock.now())?;
            crate::install::recover(&mut connection, &paths, &owner, clock.now())?;
            crate::server::recover(&mut connection, &paths, &owner, clock.now())?;
            crate::config::host_apply::recover(&mut connection, &paths, &owner, clock.now())?;
        }
        crate::delivery::store::recover(&mut connection, clock.now())?;
        let readers = vec![Reader::open(&paths)?, Reader::open(&paths)?];
        let watchdog = Watchdog::new(
            readers
                .iter()
                .map(|reader| reader.deadline.clone())
                .collect(),
        )?;
        let last_checkpoint = clock.now();
        let wal_frame_bytes =
            connection.query_row("PRAGMA page_size", [], |row| unsigned(row, 0))? + 24;
        let rename_pending = crate::transport::rename::pending_target(paths.home())?.is_some();
        Ok(Self {
            _watchdog: watchdog,
            connection,
            paths,
            clock,
            limits,
            readers,
            reader_index: 0,
            subscribers: Vec::new(),
            global_bytes: Arc::new(AtomicUsize::new(0)),
            materialization: Arc::new(Materialization::default()),
            initial_bytes: Arc::new(AtomicUsize::new(0)),
            last_maintenance: Instant::now(),
            outstanding_wal_bytes: 0,
            checkpoint_wal_bytes: 0,
            last_checkpoint,
            wal_frame_bytes,
            #[cfg(test)]
            checkpoint_count: 0,
            uncertain_commit: None,
            unit_snapshot: None,
            observation_commits: Default::default(),
            rename_pending,
            uninstall_pending,
            release_owner: false,
            _owner: owner,
            transport: None,
            #[cfg(test)]
            fault: Fault::None,
        })
    }

    fn run(
        &mut self,
        receiver: mpsc::Receiver<Envelope>,
        completed_revision: Arc<Mutex<Option<u64>>>,
    ) {
        loop {
            if let Ok(mut revision) = completed_revision.lock() {
                *revision = Some(self.connection.total_changes());
            }
            let envelope = match receiver.recv_timeout(Duration::from_secs(1)) {
                Ok(envelope) => Some(envelope),
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => None,
            };
            if let Ok(mut revision) = completed_revision.lock() {
                *revision = None;
            }
            let idle = envelope.is_none();
            let before = self.connection.total_changes();
            if let Some(envelope) = envelope {
                self.handle(envelope);
            }
            if self.release_owner {
                break;
            }
            if self.last_maintenance.elapsed() >= Duration::from_secs(30) {
                let _ = self.maintain();
                self.last_maintenance = Instant::now();
            }
            if let Ok(mut revision) = completed_revision.lock() {
                *revision = Some(self.connection.total_changes());
            }
            if idle
                || before != self.connection.total_changes()
                || self.clock.now().saturating_sub(self.last_checkpoint) >= 30
            {
                let _ = self.checkpoint_if_due(0);
            }
        }
        if let Ok(mut revision) = completed_revision.lock() {
            *revision = None;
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
        if let Err(error) = self._owner.validate() {
            reply.send(Err(error.into()));
            return;
        }
        if self.rename_pending
            && !matches!(
                &request,
                DbRequest::ReadStatus
                    | DbRequest::UnitsRevision
                    | DbRequest::LoadLaunchRoots
                    | DbRequest::Maintain
                    | DbRequest::Install(_)
                    | DbRequest::Units(
                        crate::units::Request::Read
                            | crate::units::Request::View
                            | crate::units::Request::VerificationRoots
                    )
                    | DbRequest::Framework(
                        crate::framework::jobs::Request::Policy
                            | crate::framework::jobs::Request::Roots
                    )
                    | DbRequest::Transport(
                        crate::transport::inventory::Request::Open
                            | crate::transport::inventory::Request::List
                            | crate::transport::inventory::Request::PrepareRename(_)
                            | crate::transport::inventory::Request::RenameAcknowledged(_)
                            | crate::transport::inventory::Request::ActivateRename(_)
                    )
            )
            && !matches!(
                &request,
                DbRequest::ConfigWrite(crate::config::write::Request {
                    action: crate::config::write::Action::Host {
                        action: crate::config::write::HostAction::Add,
                        ..
                    },
                    ..
                })
            )
        {
            reply.send(Err(Error::StoreBusy));
            return;
        }
        if self.uninstall_pending
            && !(matches!(&request, DbRequest::Uninstall(_))
                && crate::install::uninstall::completed(self.paths.home()).unwrap_or(false))
            && !matches!(
                &request,
                DbRequest::ReadStatus
                    | DbRequest::UnitsRevision
                    | DbRequest::LoadLaunchRoots
                    | DbRequest::Maintain
                    | DbRequest::Install(_)
                    | DbRequest::UninstallHandoff
                    | DbRequest::Units(
                        crate::units::Request::Read
                            | crate::units::Request::View
                            | crate::units::Request::VerificationRoots
                    )
                    | DbRequest::Framework(
                        crate::framework::jobs::Request::Policy
                            | crate::framework::jobs::Request::Roots
                    )
                    | DbRequest::Transport(
                        crate::transport::inventory::Request::Open
                            | crate::transport::inventory::Request::List
                    )
            )
        {
            reply.send(Err(Error::StoreBusy));
            return;
        }
        if matches!(request, DbRequest::SnapshotAndSubscribe { .. })
            && let Err(error) = self.checkpoint_if_due(0)
        {
            reply.send(Err(error));
            return;
        }
        let reader = &self.readers[self.reader_index];
        self.reader_index = (self.reader_index + 1) % self.readers.len();
        match request {
            DbRequest::UninstallHandoff => {
                let result = (|| {
                    if !crate::install::uninstall::pending(self.paths.home())? {
                        return Err(Error::Refused);
                    }
                    self.connection
                        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
                    self.release_owner = true;
                    Ok(DbReply::Maintained)
                })();
                reply.send(result);
            }
            DbRequest::SignIn(request) => {
                let result = (|| {
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    crate::runtimes::signin::apply(&mut self.connection, request, self.clock.now())
                        .map(DbReply::SignIn)
                })();
                if result.is_ok() {
                    for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                        subscriber.invalidate();
                    }
                }
                reply.send(result);
            }
            DbRequest::RuntimeCache(request) => {
                let result = (|| {
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    crate::runtimes::roster::cache(&self.connection, request, self.clock.now())
                        .map(DbReply::RuntimeCache)
                })();
                reply.send(result);
            }
            DbRequest::Providers(request) => {
                let result = (|| {
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    crate::runtimes::providers::apply(
                        &self.connection,
                        &self.paths,
                        request,
                        self.clock.now(),
                    )
                    .map(DbReply::Providers)
                })();
                reply.send(result);
            }
            DbRequest::Secrets(request) => {
                let result = (|| {
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    crate::secrets::apply(
                        &mut self.connection,
                        &self.paths,
                        &self._owner,
                        request,
                        self.clock.now(),
                    )
                    .map(DbReply::Secrets)
                })();
                if result.is_ok() {
                    for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                        subscriber.invalidate();
                    }
                }
                reply.send(result);
            }
            DbRequest::Moves(request) => {
                let changed = request.changes_state();
                let result = (|| {
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    if self.outstanding_wal_bytes.saturating_add(4 * 1024 * 1024) > 64 * 1024 * 1024
                    {
                        return Err(Error::StoreBusy);
                    }
                    crate::moves::store::apply(&mut self.connection, request, self.clock.now())
                        .map(DbReply::Moves)
                })();
                if changed && result.is_ok() {
                    for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                        subscriber.invalidate();
                    }
                }
                reply.send(result);
            }
            DbRequest::Delivery(request) => {
                let changes_state = request.changes_state();
                let before = self.connection.total_changes();
                let sequence = cursor(&self.connection).map(|value| value.0.seq);
                let result = (|| {
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    if self.outstanding_wal_bytes.saturating_add(4 * 1024 * 1024) > 64 * 1024 * 1024
                    {
                        return Err(Error::StoreBusy);
                    }
                    crate::delivery::store::apply(&mut self.connection, request, self.clock.now())
                        .map(DbReply::Delivery)
                })();
                if changes_state && result.is_ok() && self.connection.total_changes() != before {
                    self.publish_since(sequence);
                }
                reply.send(result);
            }
            DbRequest::Transport(request) => {
                let changed = !matches!(
                    &request,
                    crate::transport::inventory::Request::Open
                        | crate::transport::inventory::Request::List
                );
                let result = (|| {
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    if changed
                        && self.outstanding_wal_bytes.saturating_add(4 * 1024 * 1024)
                            > 64 * 1024 * 1024
                    {
                        return Err(Error::StoreBusy);
                    }
                    crate::transport::inventory::apply(
                        &mut self.connection,
                        &self.paths,
                        &self._owner,
                        &mut self.transport,
                        request,
                        self.clock.now(),
                    )
                    .map(DbReply::Transport)
                })();
                self.rename_pending = crate::transport::rename::pending_target(self.paths.home())
                    .map_or(true, |target| target.is_some());
                if changed {
                    for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                        subscriber.invalidate();
                    }
                }
                reply.send(result);
            }
            DbRequest::Framework(request) => {
                let changed = request.changes_state();
                let result = (|| {
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    if self.outstanding_wal_bytes.saturating_add(4 * 1024 * 1024) > 64 * 1024 * 1024
                    {
                        return Err(Error::StoreBusy);
                    }
                    crate::framework::jobs::apply(&mut self.connection, request, self.clock.now())
                        .map(DbReply::Framework)
                })();
                if changed && result.is_ok() {
                    for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                        subscriber.invalidate();
                    }
                }
                reply.send(result);
            }
            DbRequest::Sessions(request) => {
                let result = (|| {
                    self._owner.validate()?;
                    self.reconcile_commit()?;
                    crate::sessions::apply(
                        &mut self.connection,
                        &self.paths,
                        request,
                        self.clock.now(),
                    )
                    .map(DbReply::Sessions)
                })();
                reply.send(result);
            }
            DbRequest::Notifications(request) => {
                let changed = matches!(
                    &request,
                    crate::notifications::Request::Emit(_)
                        | crate::notifications::Request::Blocked { .. }
                        | crate::notifications::Request::Maintain { .. }
                );
                let result =
                    crate::notifications::apply(&mut self.connection, request, self.clock.now())
                        .map(DbReply::Notifications);
                if changed && result.is_ok() {
                    for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                        subscriber.invalidate();
                    }
                }
                reply.send(result);
            }
            DbRequest::Observations(request) => {
                match self
                    .reconcile_commit()
                    .and_then(|()| self.observation_commits.replay(&self.connection, &request))
                {
                    Ok(Some(cached)) => {
                        reply.send(Ok(DbReply::Observations(cached)));
                        return;
                    }
                    Err(error) => {
                        reply.send(Err(error));
                        return;
                    }
                    Ok(None) => {}
                }
                let before = cursor(&self.connection).map(|value| value.0.seq);
                let result = (|| {
                    self.reconcile_commit()?;
                    self.checkpoint_after_admission(4 * 1024 * 1024)?;
                    if self.outstanding_wal_bytes.saturating_add(4 * 1024 * 1024) > 64 * 1024 * 1024
                    {
                        return Err(Error::StoreBusy);
                    }
                    let floor = self.connection.query_row(
                        "SELECT clock_floor FROM meta WHERE singleton=1",
                        [],
                        |row| unsigned(row, 0),
                    )?;
                    self.observation_commits
                        .apply(&mut self.connection, request, self.clock.now().max(floor))
                        .map(DbReply::Observations)
                })();
                if matches!(
                    &result,
                    Ok(DbReply::Observations(
                        crate::observations::Reply::Committed { changed: true, .. }
                            | crate::observations::Reply::Policy(
                                crate::observations::policy::Reply::Queued { .. }
                                    | crate::observations::policy::Reply::Updated
                            )
                    ))
                ) {
                    self.publish_since(before);
                }
                reply.send(result);
            }
            DbRequest::Uninstall(request) => {
                let result = crate::install::uninstall::apply(
                    &mut self.connection,
                    &self.paths,
                    &self._owner,
                    request,
                    self.clock.now(),
                )
                .map(DbReply::Uninstalled);
                if matches!(&result, Ok(DbReply::Uninstalled(Ok((_, Some(_)))))) {
                    self.uninstall_pending = true;
                }
                reply.send(result);
            }
            DbRequest::Install(request) => {
                let result = (|| {
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    crate::install::apply(
                        &mut self.connection,
                        &self.paths,
                        &self._owner,
                        request,
                        self.clock.now(),
                    )
                    .map(DbReply::Installed)
                })();
                self.rename_pending = crate::transport::rename::pending_target(self.paths.home())
                    .map_or(true, |target| target.is_some());
                if matches!(&result, Ok(DbReply::Installed(Ok(_)))) {
                    self.uninstall_pending =
                        crate::install::uninstall::pending(self.paths.home()).unwrap_or(true);
                }
                for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                    subscriber.invalidate();
                }
                reply.send(result);
            }
            DbRequest::HostApply(request) => {
                let result = crate::config::host_apply::apply(
                    &mut self.connection,
                    &self.paths,
                    &self._owner,
                    request,
                    self.clock.now(),
                )
                .map(DbReply::HostApplied);
                reply.send(result);
            }
            DbRequest::Server(request) => {
                let result = crate::server::apply(
                    &mut self.connection,
                    &self.paths,
                    &self._owner,
                    request,
                    self.clock.now(),
                )
                .map(DbReply::Server);
                for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                    subscriber.invalidate();
                }
                reply.send(result);
            }
            DbRequest::Repos(request) => {
                let result = crate::repos::apply(
                    &mut self.connection,
                    &self._owner,
                    request,
                    self.clock.now(),
                )
                .map(DbReply::Repos);
                for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                    subscriber.invalidate();
                }
                reply.send(result);
            }
            DbRequest::Canary(request) => {
                reply.send(
                    canary::apply(&mut self.connection, request, self.clock.now())
                        .map(DbReply::Canary),
                );
            }
            DbRequest::ConfigControl(request) => {
                let result = crate::config::control::apply(
                    &mut self.connection,
                    &self.paths,
                    &self._owner,
                    request,
                    self.clock.now(),
                )
                .map(DbReply::ConfigControlled);
                reply.send(result);
            }
            DbRequest::ConfigWrite(request) => {
                let result = (|| {
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    if self.outstanding_wal_bytes.saturating_add(4 * 1024 * 1024) > 64 * 1024 * 1024
                    {
                        return Err(Error::StoreBusy);
                    }
                    let floor = self.connection.query_row(
                        "SELECT clock_floor FROM meta WHERE singleton=1",
                        [],
                        |row| unsigned(row, 0),
                    )?;
                    crate::config::write::apply(
                        &mut self.connection,
                        &self.paths,
                        &self._owner,
                        request,
                        self.clock.now().max(floor),
                    )
                    .map(DbReply::ConfigWritten)
                })();
                self.rename_pending = crate::transport::rename::pending_target(self.paths.home())
                    .map_or(true, |target| target.is_some());
                for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                    subscriber.invalidate();
                }
                reply.send(result);
            }
            DbRequest::UnitsAudit => {
                let result = (|| {
                    self.reconcile_commit()?;
                    let snapshot = crate::units::store::snapshot(&self.connection)?;
                    let eligible = crate::units::audit::eligible(
                        &mut self.connection,
                        &snapshot,
                        self.clock.now(),
                    )?;
                    Ok(DbReply::UnitsAudit(eligible.then(|| Box::new(snapshot))))
                })();
                reply.send(result);
            }
            DbRequest::UnitsRevision => {
                let result = self
                    .reconcile_commit()
                    .map(|()| DbReply::UnitsRevision(self.connection.total_changes()));
                reply.send(result);
            }
            DbRequest::Units(request) => {
                let mut changed = request.changes_state();
                let before = cursor(&self.connection).map(|value| value.0.seq);
                let result = (|| {
                    self.reconcile_commit()?;
                    self.checkpoint_after_admission(4 * 1024 * 1024)?;
                    if self.outstanding_wal_bytes.saturating_add(4 * 1024 * 1024) > 64 * 1024 * 1024
                    {
                        return Err(Error::StoreBusy);
                    }
                    let floor = self.connection.query_row(
                        "SELECT clock_floor FROM meta WHERE singleton=1",
                        [],
                        |row| unsigned(row, 0),
                    )?;
                    let now = self.clock.now().max(floor);
                    let read = matches!(request, crate::units::Request::Read);
                    let revision = self.connection.total_changes();
                    let reply = if let Some((_, snapshot)) = self
                        .unit_snapshot
                        .as_ref()
                        .filter(|(saved, _)| read && *saved == revision)
                    {
                        crate::units::Reply::Snapshot(snapshot.clone())
                    } else {
                        let reply = crate::units::store::apply(&mut self.connection, request, now)?;
                        if let crate::units::Reply::Snapshot(snapshot) = &reply {
                            self.unit_snapshot =
                                Some((self.connection.total_changes(), snapshot.clone()));
                        }
                        reply
                    };
                    changed = before.as_ref().is_ok_and(|before| {
                        cursor(&self.connection).is_ok_and(|value| value.0.seq > *before)
                    });
                    Ok(DbReply::Units(reply))
                })();
                if changed {
                    self.publish_since(before);
                }
                reply.send(result);
            }
            DbRequest::ListOperations {
                authorization,
                state,
                unit,
            } => {
                reply.send(
                    list_operations(&self.connection, &authorization, state, unit.as_deref())
                        .map(DbReply::Operations),
                );
            }
            DbRequest::ServiceStop(request) => {
                reply.send(
                    self.service_stop(request)
                        .map(|(receipt, shutdown)| DbReply::ServiceStopped { receipt, shutdown }),
                );
            }
            DbRequest::RegisterLaunchRoot(root) => {
                reply.send(
                    register_launch_root(&mut self.connection, root, self.clock.now())
                        .map(|()| DbReply::LaunchRootRegistered),
                );
            }
            DbRequest::LoadLaunchRoots => {
                reply.send(load_launch_roots(&self.connection).map(DbReply::LaunchRoots));
            }
            DbRequest::ReadStatus => reader.submit(ReadJob::Status {
                now: self.clock.now(),
                materialization: self.materialization.clone(),
                initial_bytes: self.initial_bytes.clone(),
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
                if self.subscribers.len() >= 32 || self.outstanding_wal_bytes >= 32 * 1024 * 1024 {
                    reply.send(Err(Error::StoreBusy));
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
            DbRequest::HostProposalPrepare(request) => {
                let result = (|| {
                    self._owner.validate()?;
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    crate::doctor::proposals::prepare(
                        &mut self.connection,
                        &self.paths,
                        &self._owner,
                        request,
                        self.clock.now(),
                    )
                    .map(DbReply::ConfigControlled)
                })();
                for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                    subscriber.invalidate();
                }
                reply.send(result);
            }
            DbRequest::HostProposalFailure(request) => {
                let result = (|| {
                    self._owner.validate()?;
                    self.reconcile_commit()?;
                    self.checkpoint_if_due(4 * 1024 * 1024)?;
                    crate::doctor::proposals::record_failure(
                        &mut self.connection,
                        request,
                        self.clock.now(),
                    )
                    .map(DbReply::ConfigControlled)
                })();
                for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                    subscriber.invalidate();
                }
                reply.send(result);
            }
            DbRequest::CreateDecision(request) => {
                let result = self
                    .create_decision(request)
                    .map(|receipt| DbReply::Committed(Box::new(receipt)));
                reply.send(result);
            }
            DbRequest::ValidateDecision(request) => {
                reply.send(
                    self.prepare_decision(request, true)
                        .map(|_| DbReply::DecisionValidated),
                );
            }
            DbRequest::Maintain => {
                let result = self.maintain().map(|()| DbReply::Maintained);
                reply.send(result);
            }
            DbRequest::RotateGeneration => {
                let result = self.rotate_generation().map(DbReply::Generation);
                reply.send(result);
            }
        }
    }

    fn wal_bytes(&self) -> u64 {
        std::fs::metadata(self.paths.wal()).map_or(0, |metadata| metadata.len())
    }

    fn refresh_wal_pressure(&mut self) -> Result<()> {
        let (frames, checkpointed): (i64, i64) = self
            .connection
            .prepare_cached("PRAGMA wal_checkpoint(NOOP)")?
            .query_row([], |row| Ok((row.get(1)?, row.get(2)?)))?;
        self.outstanding_wal_bytes = u64::try_from(frames.saturating_sub(checkpointed).max(0))
            .map_err(|_| Error::SchemaMismatch)?
            .saturating_mul(self.wal_frame_bytes);
        if self.outstanding_wal_bytes >= 32 * 1024 * 1024 {
            for reader in &self.readers {
                reader.deadline.cancel();
            }
        }
        Ok(())
    }

    fn checkpoint_if_due(&mut self, write_reserve: u64) -> Result<()> {
        self._owner.validate()?;
        self.checkpoint_after_admission(write_reserve)
    }

    fn checkpoint_after_admission(&mut self, write_reserve: u64) -> Result<()> {
        self.refresh_wal_pressure()?;
        if self.clock.now().saturating_sub(self.last_checkpoint) >= 30
            || self
                .outstanding_wal_bytes
                .saturating_sub(self.checkpoint_wal_bytes)
                >= 4 * 1024 * 1024
            || self.outstanding_wal_bytes.saturating_add(write_reserve) > 64 * 1024 * 1024
        {
            self.checkpoint()?;
        }
        Ok(())
    }

    fn checkpoint(&mut self) -> Result<()> {
        self._owner.validate()?;
        let (_, frames, checkpointed): (i64, i64, i64) =
            self.connection
                .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })?;
        self.outstanding_wal_bytes = u64::try_from(frames.saturating_sub(checkpointed).max(0))
            .map_err(|_| Error::SchemaMismatch)?
            .saturating_mul(self.wal_frame_bytes);
        self.checkpoint_wal_bytes = self.outstanding_wal_bytes;
        self.last_checkpoint = self.clock.now();
        #[cfg(test)]
        {
            self.checkpoint_count += 1;
        }
        if self.outstanding_wal_bytes >= 32 * 1024 * 1024 {
            for reader in &self.readers {
                reader.deadline.cancel();
            }
        }
        if frames == checkpointed && self.wal_bytes() >= 32 * 1024 * 1024 {
            self.connection.busy_timeout(Duration::ZERO)?;
            let reclaimed =
                self.connection
                    .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
                        row.get::<_, i64>(0)
                    });
            self.connection.busy_timeout(Duration::from_millis(250))?;
            reclaimed?;
        }
        Ok(())
    }

    fn create_decision(&mut self, request: CreateDecision) -> Result<CommitReceipt> {
        self.prepare_decision(request, false)?
            .ok_or(Error::SchemaMismatch)
    }

    fn prepare_decision(
        &mut self,
        request: CreateDecision,
        dry_run: bool,
    ) -> Result<Option<CommitReceipt>> {
        self._owner.validate()?;
        self.reconcile_commit()?;
        request.input.validate()?;
        self.checkpoint_if_due(4 * 1024 * 1024)?;
        if self.outstanding_wal_bytes.saturating_add(4 * 1024 * 1024) > 64 * 1024 * 1024 {
            return Err(Error::StoreBusy);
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
            if !dry_run {
                transaction.commit()?;
            }
            return Ok(Some(receipt));
        }
        request.key.validate(now)?;
        if request.expected_policy_revision != policy
            || request.authorization.policy_revision != policy
        {
            return Err(Error::RevisionChanged);
        }
        crate::framework::jobs::check_decision(
            &transaction,
            &request.authorization,
            &request.input.asker,
            now,
        )?;
        let operations: u64 = transaction.query_row(
            "SELECT count(*) FROM operations WHERE generation=?1",
            [&request.generation],
            |row| unsigned(row, 0),
        )?;
        let nonterminal: u64 = transaction.query_row("SELECT count(*) FROM operations WHERE generation=?1 AND (phase NOT IN ('succeeded','failed','cancelled') OR outcome='unknown')", [&request.generation], |row| unsigned(row,0))?;
        if operations >= 180000 || nonterminal >= 1024 {
            return Err(Error::StoreBusy);
        }
        let asker_key = match &request.input.asker {
            Asker::Unit { unit } => format!("unit:{unit}"),
            Asker::External { label, .. } => format!("label:{label}"),
            Asker::Core { label } => label
                .as_ref()
                .map_or_else(|| "core".into(), |label| format!("core:{label}")),
        };
        let open: u64 = transaction.query_row(
            "SELECT count(*) FROM decisions WHERE asker_key=?1 AND status IN ('open','moving','delivery_unknown')",
            [&asker_key],
            |row| unsigned(row, 0),
        )?;
        if open >= u64::from(self.limits.max_open) {
            return Err(Error::AskCap);
        }
        if matches!(request.input.asker, Asker::External { .. }) {
            let external: u64 = transaction.query_row(
                "SELECT count(*) FROM decisions WHERE asker_kind='external' AND status IN ('open','moving','delivery_unknown')",
                [],
                |row| unsigned(row, 0),
            )?;
            if external >= u64::from(self.limits.max_open_external) {
                return Err(Error::AskCapHost);
            }
        }
        if dry_run {
            return Ok(None);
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
            Asker::Core { .. } => "core",
        };
        transaction.execute("INSERT INTO decisions(id,host,asker_key,asker_kind,asker,question,recommendation,options,context,status,revision,created_at,updated_at,delivery) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,'open',1,?10,?10,?11)", params![id,decision.host,asker_key,asker_kind,serde_json::to_string(&decision.input.asker)?,decision.input.question,decision.input.recommendation,serde_json::to_string(&decision.input.options)?,decision.input.context,db(now)?,delivery])?;
        if let Some(action) = &decision.input.action {
            transaction.execute(
                "INSERT INTO decision_actions(decision,content) VALUES(?1,?2)",
                params![id, action.to_string()],
            )?;
        }
        let before = cursor(&transaction)?.0.seq;
        crate::notifications::emit(
            &transaction,
            &crate::notifications::Event {
                kind: "decision".into(),
                level: "normal".into(),
                unit: match &decision.input.asker {
                    Asker::Unit { unit } => Some(unit.clone()),
                    _ => None,
                },
                title: "Decision requested".into(),
                body: decision.input.question.clone(),
                key: format!("decision:{id}"),
                data: serde_json::json!({"id":id}),
            },
            now,
        )?;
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
        let events = {
            let mut statement = transaction.prepare("SELECT seq,transaction_id,kind,entity_id,revision,visibility,payload,created_at FROM events WHERE seq>?1 ORDER BY seq")?;
            statement
                .query_map([db(before)?], |row| {
                    Ok(Arc::new(Event {
                        cursor: Cursor {
                            generation: cursor.generation.clone(),
                            seq: unsigned(row, 0)?,
                        },
                        transaction_id: row.get(1)?,
                        kind: row.get(2)?,
                        entity_id: row.get(3)?,
                        revision: unsigned(row, 4)?,
                        visibility: row.get(5)?,
                        payload: row.get(6)?,
                        created_at: unsigned(row, 7)?,
                    }))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?
        };
        self.uncertain_commit = Some((request.generation.clone(), request.key.random.clone()));
        transaction.commit()?;
        #[cfg(test)]
        if self.fault == Fault::DropPublish {
            return Err(Error::Closed);
        }
        for event in events {
            let event_bytes = serde_json::to_vec(event.as_ref())?.len();
            self.subscribers.retain(|subscriber| {
                if let Some(subscriber) = subscriber.upgrade() {
                    subscriber.publish(event.clone(), event_bytes);
                    true
                } else {
                    false
                }
            });
        }
        self.uncertain_commit = None;
        Ok(Some(receipt))
    }

    fn service_stop(&mut self, request: ServiceStop) -> Result<(Option<StopReceipt>, bool)> {
        self._owner.validate()?;
        self.reconcile_commit()?;
        if !matches!(
            request.authorization.inspect,
            crate::operations::InspectionScope::Operator
        ) {
            return Err(Error::Refused);
        }
        if !request.dry_run {
            self.checkpoint_if_due(4 * 1024 * 1024)?;
        }
        if self.outstanding_wal_bytes.saturating_add(4 * 1024 * 1024) > 64 * 1024 * 1024 {
            return Err(Error::StoreBusy);
        }
        let canonical = serde_json::to_vec(&(1u8, "service_stop", 0u64, request.key.issued_at))?;
        let payload_hash = hash(&canonical);
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (generation, policy, host): (String, u64, String) = transaction.query_row(
            "SELECT generation,policy_revision,host_identity FROM meta WHERE singleton=1",
            [],
            |row| Ok((row.get(0)?, unsigned(row, 1)?, row.get(2)?)),
        )?;
        let now = update_floor(&transaction, self.clock.now())?;
        if generation != request.generation {
            return Err(Error::IdempotencyConflict("generation"));
        }
        let existing: Option<(String, String, Option<String>)> = transaction.query_row(
            "SELECT principal_key,payload_hash,result FROM operations WHERE request_key=?1 AND generation=?2",
            params![request.key.random, request.generation],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).optional()?;
        if let Some((principal, stored_hash, result)) = existing {
            if principal != request.authorization.principal_key || stored_hash != payload_hash {
                return Err(Error::IdempotencyConflict("payload_or_principal"));
            }
            let receipt =
                serde_json::from_str(&result.ok_or(Error::IdempotencyConflict("key_expired"))?)?;
            if !request.dry_run {
                transaction.commit()?;
            }
            return Ok((Some(receipt), false));
        }
        request.key.validate(now)?;
        if request.authorization.policy_revision != policy {
            return Err(Error::RevisionChanged);
        }
        let operations: u64 = transaction.query_row(
            "SELECT count(*) FROM operations WHERE generation=?1",
            [&generation],
            |row| unsigned(row, 0),
        )?;
        let nonterminal: u64 = transaction.query_row(
            "SELECT count(*) FROM operations WHERE generation=?1 AND (phase NOT IN ('succeeded','failed','cancelled') OR outcome='unknown')",
            [&generation], |row| unsigned(row, 0),
        )?;
        if operations >= 180000 || nonterminal >= 1024 {
            return Err(Error::StoreBusy);
        }
        if request.dry_run {
            return Ok((None, false));
        }
        let operation_id = format!("op-{}", random_hex(16)?);
        transaction.execute(
            "INSERT INTO operations(generation,id,request_key,issued_at,principal_key,payload_hash,payload,kind,phase,outcome,revision,result,created_at,updated_at,policy_revision) VALUES(?1,?2,?3,?4,?5,?6,?7,'service_stop','accepted','confirmed',1,NULL,?8,?8,?9)",
            params![generation,operation_id,request.key.random,db(request.key.issued_at)?,request.authorization.principal_key,payload_hash,canonical,db(now)?,db(policy)?],
        )?;
        transaction.execute(
            "INSERT INTO events(transaction_id,kind,entity_id,revision,visibility,payload,created_at) VALUES(?1,'service.stop_requested',?2,1,'public','{}',?3)",
            params![random_hex(16)?, host, db(now)?],
        )?;
        let seq =
            u64::try_from(transaction.last_insert_rowid()).map_err(|_| Error::SchemaMismatch)?;
        let receipt = StopReceipt {
            operation_id: operation_id.clone(),
            cursor: Cursor { generation, seq },
            command: "service stop".into(),
            result: serde_json::json!({"stopped": true, "units_preserved": true}),
        };
        transaction.execute(
            "UPDATE operations SET phase='succeeded',revision=2,result=?1 WHERE id=?2",
            params![serde_json::to_string(&receipt)?, operation_id],
        )?;
        self.uncertain_commit = Some((request.generation, request.key.random));
        transaction.commit()?;
        self.uncertain_commit = None;
        Ok((Some(receipt), true))
    }

    fn publish_since(&mut self, before: Result<u64>) {
        let events = (|| -> Result<Vec<Arc<Event>>> {
            let before = before?;
            let generation = cursor(&self.connection)?.0.generation;
            let mut statement = self.connection.prepare("SELECT seq,transaction_id,kind,entity_id,revision,visibility,payload,created_at FROM events WHERE seq>?1 ORDER BY seq LIMIT 257")?;
            let events = statement
                .query_map([db(before)?], |row| {
                    Ok(Arc::new(Event {
                        cursor: Cursor {
                            generation: generation.clone(),
                            seq: unsigned(row, 0)?,
                        },
                        transaction_id: row.get(1)?,
                        kind: row.get(2)?,
                        entity_id: row.get(3)?,
                        revision: unsigned(row, 4)?,
                        visibility: row.get(5)?,
                        payload: row.get(6)?,
                        created_at: unsigned(row, 7)?,
                    }))
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            if events.is_empty() || events.len() > 256 {
                return Err(Error::StoreBusy);
            }
            Ok(events)
        })();
        match events {
            Ok(events) => {
                for event in events {
                    let Ok(bytes) = serde_json::to_vec(event.as_ref()) else {
                        for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                            subscriber.invalidate();
                        }
                        return;
                    };
                    for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                        subscriber.publish(event.clone(), bytes.len());
                    }
                }
            }
            Err(_) => {
                for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                    subscriber.invalidate();
                }
            }
        }
    }

    fn reconcile_commit(&mut self) -> Result<()> {
        if let Some((generation, key)) = &self.uncertain_commit {
            if !self.connection.is_autocommit() {
                self.connection.execute_batch("ROLLBACK")?;
            }
            let _: Option<String> = self
                .connection
                .query_row(
                    "SELECT id FROM operations WHERE generation=?1 AND request_key=?2",
                    params![generation, key],
                    |row| row.get(0),
                )
                .optional()?;
            for subscriber in self.subscribers.iter().filter_map(Weak::upgrade) {
                subscriber.invalidate();
            }
            self.uncertain_commit = None;
        }
        Ok(())
    }

    fn rotate_generation(&mut self) -> Result<String> {
        self._owner.validate()?;
        self.reconcile_commit()?;
        let trust = self.transport.as_ref().map(|context| context.trust.clone());
        let mut persist = || {
            let transaction = self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            update_floor(&transaction, self.clock.now())?;
            let generation = random_hex(16)?;
            transaction.execute("UPDATE meta SET generation=?1,migration_epoch=migration_epoch+1,oldest_retained_seq=0 WHERE singleton=1",[&generation])?;
            transaction.execute("DELETE FROM events", [])?;
            transaction.execute("DELETE FROM sqlite_sequence WHERE name='events'", [])?;
            transaction.commit()?;
            Ok(generation)
        };
        let result = if let Some(trust) = trust {
            trust.transition_generation(persist)
        } else {
            persist()
        };
        self.transport = None;
        let generation = result?;
        let epoch: u64 = self.connection.query_row(
            "SELECT migration_epoch FROM meta WHERE singleton=1",
            [],
            |row| unsigned(row, 0),
        )?;
        crate::migrate::selector::save(
            self.paths.home(),
            &crate::migrate::selector::Selector {
                format: 1,
                home_identity: crate::migrate::selector::home_identity(self.paths.home())?,
                engine: "rust".into(),
                migration_epoch: epoch,
                generation: generation.clone(),
            },
        )?;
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
        let before = self.connection.total_changes();
        let result = self.maintain_retention();
        self.observation_commits
            .maintenance(before, self.connection.total_changes());
        result
    }

    fn maintain_retention(&mut self) -> Result<()> {
        self._owner.validate()?;
        if self.uninstall_pending {
            return Ok(());
        }
        self.reconcile_commit()?;
        loop {
            self._owner.validate()?;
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
            let referenced = operation_references(&transaction)?;
            let deleted = transaction.execute(&format!("DELETE FROM operations WHERE id IN (SELECT id FROM operations WHERE phase IN ('succeeded','failed','cancelled') AND outcome!='unknown' AND updated_at<?1{referenced} LIMIT 1000)"), [db(now.saturating_sub(8 * 86400))?])?;
            transaction.commit()?;
            if removed < 1000 && deleted < 1000 && compacted < 1000 {
                break;
            }
        }
        self.checkpoint_if_due(0)
    }
}

fn operation_references(connection: &Connection) -> Result<String> {
    let quote = |name: String| format!("\"{}\"", name.replace('"', "\"\""));
    let mut statement = connection.prepare("SELECT m.name,f.\"from\" FROM sqlite_schema m JOIN pragma_foreign_key_list(m.name) f WHERE m.type='table' AND f.\"table\"='operations' AND upper(f.on_delete) NOT IN ('CASCADE','SET NULL','SET DEFAULT') ORDER BY 1,2")?;
    let references = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(references
        .into_iter()
        .map(|(table, column)| {
            format!(
                " AND NOT EXISTS(SELECT 1 FROM {} WHERE {}=operations.id)",
                quote(table),
                quote(column)
            )
        })
        .collect())
}

pub(crate) fn update_floor(connection: &Connection, wall: u64) -> Result<u64> {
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

#[cfg(test)]
fn read_status(connection: &mut Connection, now: u64) -> Result<Status> {
    read_status_bounded(connection, now, 16 * 1024 * 1024)
}

fn read_status_bounded(connection: &mut Connection, now: u64, limit: usize) -> Result<Status> {
    let transaction = connection.transaction()?;
    let (host_identity, clock_floor): (String, u64) = transaction.query_row(
        "SELECT host_identity,clock_floor FROM meta WHERE singleton=1",
        [],
        |row| Ok((row.get(0)?, unsigned(row, 1)?)),
    )?;
    let (cursor, _) = cursor(&transaction)?;
    let decisions = read_decisions(&transaction, Instant::now(), limit.saturating_sub(1024))?;
    transaction.commit()?;
    Ok(Status {
        host_identity,
        cursor,
        clock_floor,
        clock_lag: now.saturating_add(300) < clock_floor,
        decisions,
    })
}

pub(crate) fn read_decisions(
    connection: &Connection,
    start: Instant,
    limit: usize,
) -> Result<Vec<Decision>> {
    let mut statement = connection.prepare("SELECT id,host,asker,question,recommendation,options,context,status,revision,created_at,updated_at,answer,answered_at,answered_by,delivery,delivered,delivered_at,delivered_via,moving_from_status,moving_to FROM decisions ORDER BY created_at,id")?;
    let mut rows = statement.query([])?;
    let mut decisions = Vec::new();
    let mut bytes = 0;
    while let Some(row) = rows.next()? {
        let decision = Decision {
            id: row.get(0)?,
            host: row.get(1)?,
            input: DecisionInput {
                action: connection
                    .query_row(
                        "SELECT content FROM decision_actions WHERE decision=?1",
                        [row.get::<_, String>(0)?],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?
                    .map(|content| serde_json::from_str(&content))
                    .transpose()?,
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
    let operation = connection.query_row("SELECT id,principal_key,phase,outcome,revision,result,created_at,updated_at,policy_revision FROM operations WHERE id=?1", [id], |row| Ok(Operation { id: row.get(0)?, principal_key: row.get(1)?, phase: row.get(2)?, outcome: row.get(3)?, revision: unsigned(row,4)?, result: row.get(5)?, created_at: unsigned(row,6)?, updated_at: unsigned(row,7)?, policy_revision:unsigned(row,8)? })).optional()?.ok_or(Error::NotFound)?;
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
    unit_view: &mut Option<(i64, crate::units::view::SharedSnapshot)>,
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
    let _guard = MaterializationGuard::acquire(materialization)?;
    #[cfg(test)]
    if let Some(hook) = &seam {
        hook(SnapshotSeam::BeforePin);
    }
    let version: i64 = connection.pragma_query_value(None, "data_version", |row| row.get(0))?;
    let transaction = connection.transaction()?;
    let (head, oldest) = cursor(&transaction)?;
    let pinned_version: i64 =
        transaction.pragma_query_value(None, "data_version", |row| row.get(0))?;
    if version != pinned_version {
        *unit_view = None;
    }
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
                let units = if let Some((_, units)) = unit_view
                    .as_ref()
                    .filter(|(saved, _)| version == pinned_version && *saved == pinned_version)
                {
                    Ok(units.clone())
                } else {
                    crate::units::view::read(&transaction)
                        .and_then(crate::units::view::SharedSnapshot::new)
                        .inspect(|units| {
                            if version == pinned_version {
                                *unit_view = Some((pinned_version, units.clone()));
                            }
                        })
                };
                match units {
                    Ok(units) => {
                        if start.elapsed() > Duration::from_secs(5) {
                            subscription.resync();
                            return Ok(subscription);
                        }
                        if (!units.view().units.is_empty() || !units.view().history.is_empty())
                            && !subscription.push_initial(Frame::SnapshotUnits(units))?
                        {
                            return Ok(subscription);
                        }
                    }
                    Err(Error::StoreBusy) => {
                        subscription.resync();
                        return Ok(subscription);
                    }
                    Err(error) => return Err(error),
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

#[derive(Default)]
struct Materialization {
    active: Mutex<bool>,
    changed: Condvar,
    admitted: AtomicUsize,
}
struct MaterializationGuard(Arc<Materialization>, bool);
impl MaterializationGuard {
    fn acquire(shared: Arc<Materialization>) -> Result<Self> {
        shared
            .admitted
            .try_update(Ordering::AcqRel, Ordering::Relaxed, |count| {
                (count < 2).then_some(count + 1)
            })
            .map_err(|_| Error::StoreBusy)?;
        let mut admitted = Self(shared, false);
        {
            let active = admitted.0.active.lock().map_err(|_| Error::Closed)?;
            let (mut active, timeout) = admitted
                .0
                .changed
                .wait_timeout_while(active, Duration::from_secs(5), |active| *active)
                .map_err(|_| Error::Closed)?;
            if timeout.timed_out() {
                return Err(Error::StoreBusy);
            }
            *active = true;
        }
        admitted.1 = true;
        Ok(admitted)
    }
}
impl Drop for MaterializationGuard {
    fn drop(&mut self) {
        if self.1
            && let Ok(mut active) = self.0.active.lock()
        {
            *active = false;
        }
        self.0.admitted.fetch_sub(1, Ordering::AcqRel);
        self.0.changed.notify_one();
    }
}

pub(crate) fn db(value: u64) -> rusqlite::Result<i64> {
    i64::try_from(value).map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
}

pub(crate) fn unsigned(row: &rusqlite::Row<'_>, column: usize) -> rusqlite::Result<u64> {
    let value: i64 = row.get(column)?;
    u64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(column, value))
}

pub(crate) fn optional_unsigned(
    row: &rusqlite::Row<'_>,
    column: usize,
) -> rusqlite::Result<Option<u64>> {
    let value: Option<i64> = row.get(column)?;
    value
        .map(|value| {
            u64::try_from(value)
                .map_err(|_| rusqlite::Error::IntegralValueOutOfRange(column, value))
        })
        .transpose()
}

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta(singleton INTEGER PRIMARY KEY CHECK(singleton=1),schema_version INTEGER NOT NULL,host_identity TEXT NOT NULL,generation TEXT NOT NULL,migration_epoch INTEGER NOT NULL,oldest_retained_seq INTEGER NOT NULL,rust_accepted INTEGER NOT NULL,clock_floor INTEGER NOT NULL,policy_revision INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS launch_roots(launch_id TEXT PRIMARY KEY,unit_id TEXT NOT NULL,pid INTEGER NOT NULL,native_start TEXT NOT NULL,boot_id TEXT NOT NULL,uid INTEGER NOT NULL,gid INTEGER NOT NULL,restrictions TEXT NOT NULL,created_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS decisions(id TEXT PRIMARY KEY,host TEXT NOT NULL,asker_key TEXT NOT NULL,asker_kind TEXT NOT NULL,asker TEXT NOT NULL,question TEXT NOT NULL,recommendation TEXT NOT NULL,options TEXT NOT NULL,context TEXT NOT NULL,status TEXT NOT NULL,revision INTEGER NOT NULL,created_at INTEGER NOT NULL,updated_at INTEGER NOT NULL,answer TEXT,answered_at INTEGER,answered_by TEXT,delivery TEXT NOT NULL,delivered INTEGER NOT NULL DEFAULT 0,delivered_at INTEGER,delivered_via TEXT,moving_from_status TEXT,moving_to TEXT);
CREATE TABLE IF NOT EXISTS decision_actions(decision TEXT PRIMARY KEY REFERENCES decisions(id) ON DELETE CASCADE,content TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS decisions_order ON decisions(created_at,id);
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

pub fn read_helper_roots(
    home: &std::path::Path,
    uid: u32,
) -> Result<Vec<crate::identity::HelperRoot>> {
    read_launch_roots(home, uid)?;
    let database = home.join("state/control.sqlite3");
    if !database.exists() {
        return Ok(Vec::new());
    }
    let (mut connection, _idle) = identity_reader(home, &database)?;
    let exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='framework_jobs')",
        [],
        |row| row.get(0),
    )?;
    if !exists {
        return Ok(Vec::new());
    }
    match crate::framework::jobs::apply(
        &mut connection,
        crate::framework::jobs::Request::Roots,
        SystemClock.now(),
    )? {
        crate::framework::jobs::Reply::Roots(roots) => Ok(roots),
        _ => Err(Error::Closed),
    }
}
