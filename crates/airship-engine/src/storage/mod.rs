#[cfg(test)]
use roots::identity_reader;
mod roots;
pub(crate) use roots::load_launch_roots;
use roots::register_launch_root;
pub use roots::{LaunchRoot, read_helper_roots, read_launch_roots};
mod reader;
mod revision;
pub use revision::Revision;
mod writer;
use reader::cursor;
pub(crate) use reader::read_decisions;
#[cfg(test)]
use reader::{lookup_operation, read_status};
mod database;
mod decisions;
mod dispatch;
mod maintenance;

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
    Stop {
        step: &'static str,
        cause: Box<Error>,
    },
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
            Self::Stop { step, cause } => {
                write!(formatter, "Stop failed while {step}: ")?;
                match cause.as_ref() {
                    Self::Io(error) => error.fmt(formatter),
                    other => other.fmt(formatter),
                }
            }
            Self::Io(error) => write!(formatter, "Storage IO failure ({})", error.kind()),
            Self::Sqlite(error) => match error.sqlite_error_code() {
                Some(code) => write!(formatter, "Storage database failure ({code:?})"),
                None => formatter.write_str("Storage database failure"),
            },
            Self::Json(_) => formatter.write_str("Storage serialization failure"),
            Self::Paths(error) => write!(formatter, "{error}"),
            Self::InvalidRequest(field) => write!(formatter, "Invalid request: {field}"),
            Self::FieldTooLong(field) => {
                write!(formatter, "Value is too long: {}", field.replace('_', " "))
            }
            Self::AnswerForgery => {
                formatter.write_str("That answer does not match the open question")
            }
            Self::DeliveryCode(code) => formatter.write_str(delivery_message(code)),
            Self::AskCap => formatter.write_str("Too many open questions for this unit"),
            Self::AskCapHost => formatter.write_str("Too many open questions on this host"),
            Self::IdempotencyConflict(_) => {
                formatter.write_str("This request id was already used for a different request")
            }
            Self::RevisionChanged => formatter.write_str("This changed before the update applied"),
            Self::StoreBusy => formatter.write_str("Airship is busy; try again in a moment"),
            Self::SchemaMismatch => formatter.write_str("Stored data has an unexpected format"),
            Self::MigrationRequired => formatter.write_str("Stored data needs a migration"),
            Self::NotFound => formatter.write_str("Not found"),
            Self::Refused => formatter.write_str("Only the operator can do this"),
            Self::Random => formatter.write_str("Secure random bytes are unavailable"),
            Self::Closed => formatter.write_str("Airship is shutting down"),
        }
    }
}

fn delivery_message(code: &str) -> &'static str {
    match code {
        "queue_changed" => "The queue changed before this action applied",
        "queue_delivering" => "That message is already being delivered",
        "queue_message_not_found" => "That message is no longer queued",
        "busy" => "The agent is busy; try again in a moment",
        "timeout" => "Timed out waiting for the agent",
        "unit_not_found" => "That session no longer exists",
        "unit_moving" => "That session is moving to another host",
        "outbox_full" => "Too many messages are waiting; let some deliver first",
        "operator_only" => "Only the operator can do this",
        "not_submitted" => "The message was not submitted",
        "content_too_large" => "The message is too large",
        "already_answered" => "That question was already answered",
        "decision_not_found" => "That decision no longer exists",
        "decision_moving" => "That decision is moving with its session",
        "decision_delivery_unknown" => "The answer's delivery could not be confirmed",
        "decision_not_unknown" => "That answer's delivery is already settled",
        "bad_args" | "invalid_value" => "The request was not valid",
        "attachment_source_missing" => "The attached file is no longer available",
        "attachment_type_unsupported" => "That kind of attachment is not supported",
        "attachment_range_invalid" => "The attached line range is not valid",
        "attachment_changed" => "The attached file changed after it was added",
        "attachment_too_large" => "The attachment is too large",
        "attachment_upload_failed" => "The attachment could not be uploaded",
        _ => "The request could not be completed",
    }
}
impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Stop { cause, .. } => Some(cause.as_ref()),
            _ => None,
        }
    }
}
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
    SettingsProposalApply(crate::config::proposals::Apply),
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
    UnitsRevision(Revision),
    UnitsAudit(Option<Arc<crate::units::Snapshot>>),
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
                DbRequest::SettingsProposalApply(request) => request.bytes()?,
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
    completed_revision: Arc<Mutex<Option<Revision>>>,
    changes: tokio::sync::watch::Sender<u64>,
    launches: crate::framework::queue::Queue,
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
    unit_changes: revision::UnitChanges,
    unit_snapshot: Option<(u64, Arc<crate::units::Snapshot>)>,
    unit_roots: Option<(u64, Vec<crate::identity::ManagedRoot>)>,
    observation_commits: crate::observations::store::CommitCache,
    helper_roots: crate::framework::jobs::RootCache,
    read_memo: ReadMemo,
    rename_pending: bool,
    uninstall_pending: bool,
    release_owner: bool,
    _owner: OwnerLock,
    #[cfg(test)]
    fault: Fault,
}

#[derive(Default)]
struct ReadMemo {
    moves: [Option<(u64, Vec<crate::moves::Record>)>; 2],
    delivery: [Option<(u64, Vec<String>)>; 2],
    #[cfg(test)]
    hits: usize,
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

pub(crate) fn active_operation_count(connection: &Connection) -> Result<u64> {
    Ok(
        connection.query_row("SELECT count(*) FROM active_operations", [], |row| {
            unsigned(row, 0)
        })?,
    )
}

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta(singleton INTEGER PRIMARY KEY CHECK(singleton=1),schema_version INTEGER NOT NULL,host_identity TEXT NOT NULL,generation TEXT NOT NULL,migration_epoch INTEGER NOT NULL,oldest_retained_seq INTEGER NOT NULL,rust_accepted INTEGER NOT NULL,clock_floor INTEGER NOT NULL,policy_revision INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS launch_roots(launch_id TEXT PRIMARY KEY,unit_id TEXT NOT NULL,pid INTEGER NOT NULL,native_start TEXT NOT NULL,boot_id TEXT NOT NULL,uid INTEGER NOT NULL,gid INTEGER NOT NULL,restrictions TEXT NOT NULL,created_at INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS decisions(id TEXT PRIMARY KEY,host TEXT NOT NULL,asker_key TEXT NOT NULL,asker_kind TEXT NOT NULL,asker TEXT NOT NULL,question TEXT NOT NULL,recommendation TEXT NOT NULL,options TEXT NOT NULL,context TEXT NOT NULL,status TEXT NOT NULL,revision INTEGER NOT NULL,created_at INTEGER NOT NULL,updated_at INTEGER NOT NULL,answer TEXT,answered_at INTEGER,answered_by TEXT,delivery TEXT NOT NULL,delivered INTEGER NOT NULL DEFAULT 0,delivered_at INTEGER,delivered_via TEXT,moving_from_status TEXT,moving_to TEXT);
CREATE TABLE IF NOT EXISTS decision_actions(decision TEXT PRIMARY KEY REFERENCES decisions(id) ON DELETE CASCADE,content TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS decisions_order ON decisions(created_at,id);
CREATE INDEX IF NOT EXISTS decisions_asker ON decisions(asker_key,status);
CREATE TABLE IF NOT EXISTS operations(generation TEXT NOT NULL,id TEXT PRIMARY KEY,request_key TEXT NOT NULL,issued_at INTEGER NOT NULL,principal_key TEXT NOT NULL,payload_hash TEXT NOT NULL,payload BLOB,kind TEXT NOT NULL,phase TEXT NOT NULL,outcome TEXT NOT NULL,revision INTEGER NOT NULL,result TEXT,created_at INTEGER NOT NULL,updated_at INTEGER NOT NULL,deadline INTEGER,policy_revision INTEGER NOT NULL,UNIQUE(generation,request_key));
CREATE VIEW IF NOT EXISTS active_operations AS SELECT * FROM operations WHERE (phase NOT IN ('succeeded','failed','cancelled') OR outcome='unknown') AND NOT(kind='send' AND phase IN ('delivery_unknown','cancelled'));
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
mod memo_tests;
#[cfg(test)]
mod message_tests;
#[cfg(test)]
mod tests;
