mod lifecycle;
pub(crate) use lifecycle::admit_run;
#[cfg(test)]
use lifecycle::drain;
#[cfg(test)]
pub(crate) use lifecycle::overloaded;
pub use lifecycle::run;
pub(super) use lifecycle::run_inner;
mod connection;
use connection::connection;
use connection::explain;
use connection::external;
use connection::finish;
use connection::refused;
mod dispatch;
use dispatch::dispatch;
use dispatch::dispatch_secret;
mod public;
pub(crate) use public::bound_status;
pub use public::empty_host;
pub use public::now;
pub use public::public_decision;
use public::public_operation;
use public::public_whoami;

mod audit;
mod boxed;
use boxed::boxed;
mod jobs;
mod tiers;
mod titles;
use jobs::Jobs;
#[path = "../bridge_service/mod.rs"]
mod bridge;
mod checkpoints;
mod config;
mod delivery;
pub(crate) mod doctor;
mod framework;
mod framework_cmds;
mod helpers;
pub(crate) mod host_cmds;
pub(crate) mod install;
mod lane_run;
mod launch;
mod moves;
mod observations;
mod placement;
mod readings;
mod repo_cmds;
mod requests;
mod retry;
mod runners;
mod runtime_cmds;
pub(crate) mod server_cmds;
pub(crate) mod session_cmds;
mod sessions;
mod settings;
mod stall;
mod status_memo;
#[cfg(test)]
mod status_tests;
mod terminal;
mod units;
mod worktrees;
use crate::async_util::{
    Either::{Left, Right},
    race,
};
use crate::inspector::NativeProcessInspector;
use crate::wire;
use airship_engine::{
    config::Config,
    decisions::{Asker, CreateDecision, Decision, DecisionInput, DecisionLimits},
    events::{Cursor as EngineCursor, Frame},
    host::process::ProcessInspector,
    identity::{self, ManagedRoot, ManagedRoots, PeerCredentials, Principal, VerifiedCaller},
    operations::{Authorization, Operation, RequestKey},
    paths::Paths,
    storage::{self, Clock, DbReply, DbRequest, OperationState, Status, SystemClock, Writer},
};
use airship_protocol::{
    CommandId, catalog,
    ipc::{Cursor, Invocation, Message, OperationId},
    public::{Caller, CallerMay, Envelope, ErrorRecord, Whoami},
};
pub use install::maintenance_owner;
use serde_json::{Value, json};
use std::{
    io,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::{UnixListener, UnixStream},
    sync::{Semaphore, watch},
    task::JoinSet,
};

pub(crate) const INTERRUPTED: &str = "interrupted";
const OWNERSHIP_DEADLINE: Duration = Duration::from_secs(2);
const OWNERSHIP_PAUSE: Duration = Duration::from_millis(20);

pub(crate) fn read_prompt(path: &Path, limit: usize) -> Result<String, ErrorRecord> {
    use std::io::Read;
    let unreadable = |failure: io::Error| {
        error(
            "invalid_value",
            format!("cannot read prompt file {}: {failure}", path.display()),
        )
    };
    let mut body = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(limit as u64 + 1).read_to_end(&mut body))
        .map_err(unreadable)?;
    if body.len() > limit {
        let mut failure = error(
            "content_too_large",
            format!(
                "prompt file {} exceeds {} MiB",
                path.display(),
                limit / (1024 * 1024)
            ),
        );
        failure.details = json!({"limit": limit});
        return Err(failure);
    }
    String::from_utf8(body)
        .map_err(|failure| unreadable(io::Error::new(io::ErrorKind::InvalidData, failure)))
}

pub fn error(code: &str, message: impl Into<String>) -> ErrorRecord {
    let message = message.into();
    ErrorRecord::registered(code, &message).unwrap_or_else(|| ErrorRecord::usage(message))
}

pub(crate) const SHORTEN: &str = "Shorten the prompt, or save the long text in a file on the target host and start with a prompt that names it";

pub(crate) fn launch_error(failure: airship_engine::runtimes::AdapterError) -> ErrorRecord {
    let mut record = error(&failure.code, failure.message);
    if record.code == "content_too_large" {
        record.hint = Some(SHORTEN.into());
    }
    record
}

pub fn storage_error(failure: storage::Error) -> ErrorRecord {
    if let storage::Error::Stop { step, cause } = failure {
        let diagnostic = match cause.as_ref() {
            storage::Error::Io(error) => Some(error.to_string()),
            _ => None,
        };
        let mut record = storage_error(*cause);
        if let Some(diagnostic) = diagnostic {
            record.message = diagnostic;
        }
        record.message = format!("Stop failed while {step}: {}", record.message);
        return record;
    }
    if let storage::Error::InvalidRequest("operation_size") = failure {
        let mut record = error(
            "content_too_large",
            "the request exceeds the 1 MiB operation limit, which includes JSON escaping and metadata",
        );
        record.details = json!({"limit": airship_engine::operations::OPERATION_LIMIT});
        record.hint = Some(SHORTEN.into());
        return record;
    }
    let code = match &failure {
        storage::Error::DeliveryCode(code) => code,
        storage::Error::OperationTotalsPending => "requirement_missing",
        storage::Error::MigrationRequired => "migration_required",
        storage::Error::NotFound => "operation_not_found",
        storage::Error::Refused => "operator_only",
        storage::Error::StoreBusy => "store_busy",
        storage::Error::IdempotencyConflict(_) => "idempotency_conflict",
        storage::Error::AnswerForgery => "answer_forgery",
        storage::Error::AskCap => "ask_cap",
        storage::Error::AskCapHost => "ask_cap_host",
        storage::Error::FieldTooLong(_) => "field_too_long",
        storage::Error::InvalidRequest(_) => "invalid_value",
        storage::Error::Paths(airship_engine::paths::Error::OwnerBusy) => "store_busy",
        _ => "internal",
    };
    let mut record = error(code, failure.to_string());
    if let storage::Error::IdempotencyConflict(reason) = failure {
        record.details = json!({"reason": reason});
    }
    record
}

fn cursor(value: EngineCursor) -> Cursor {
    Cursor {
        generation: value.generation,
        seq: value.seq,
    }
}

fn scope<'a>(host: &'a str, uid: u32, roots: &'a [ManagedRoot]) -> ManagedRoots<'a> {
    ManagedRoots {
        lookup: None,
        origin_host: host,
        owner_uid: uid,
        roots,
    }
}

enum CallerCheck {
    Local,
    Helpers,
    Mutation,
}

struct Service {
    writer: Arc<Writer>,
    home: PathBuf,
    host: String,
    uid: u32,
    roots: Arc<std::sync::RwLock<Vec<ManagedRoot>>>,
    units: Option<units::Context>,
    generation: String,
    stop: watch::Sender<bool>,
    ingress: Arc<Semaphore>,
    jobs: Jobs,
    tick_gate: Arc<tokio::sync::Mutex<session_cmds::completions::Forwarding>>,
    completion_schedule: std::sync::Mutex<session_cmds::completions::Schedule>,
    maintenance: std::sync::atomic::AtomicBool,
    maintenance_owner: bool,
    identity_maintenance: std::sync::atomic::AtomicBool,
    upgrade_maintenance: std::sync::atomic::AtomicBool,
    connections: requests::Connections,
    uninstall: std::sync::Mutex<Option<airship_engine::install::uninstall::Plan>>,
}

enum ReplySink<'a> {
    Multiplexed(
        &'a airship_engine::transport::ChannelResponder,
        &'a airship_engine::transport::DelegatedCaller,
    ),
    Local(&'a mut UnixStream),
    Fanout {
        accepted: &'a tokio::sync::mpsc::Sender<(Message, tokio::sync::oneshot::Sender<()>)>,
        envelope: &'a mut Option<Envelope>,
        host: &'a str,
    },
    Delegated(
        &'a mut airship_engine::transport::AuthenticatedChannel<UnixStream>,
        &'a airship_engine::transport::DelegatedCaller,
    ),
}
impl ReplySink<'_> {
    async fn send(&mut self, message: Message) -> io::Result<()> {
        match self {
            Self::Local(stream) => wire::send(*stream, message).await,
            Self::Fanout {
                accepted,
                envelope: result,
                host,
            } => match message {
                Message::Accepted { .. } => {
                    let (sent, received) = tokio::sync::oneshot::channel();
                    accepted
                        .send((message, sent))
                        .await
                        .map_err(|_| io::Error::other("fan-out observer closed"))?;
                    received.await.map_err(io::Error::other)
                }
                Message::Reply {
                    mut envelope,
                    operation_id,
                    ..
                } => {
                    if let Some(failure) = &mut envelope.error
                        && let Some(operation) = operation_id
                    {
                        if !failure.details.is_object() {
                            failure.details = json!({});
                        }
                        failure.details["operation_id"] = json!(operation.as_str());
                        failure.details["inspect"] = json!(format!(
                            "airship operation show {} --host {}",
                            operation.as_str(),
                            host
                        ));
                    }
                    **result = Some(envelope);
                    Ok(())
                }
                _ => Err(io::Error::other("invalid fan-out response")),
            },
            Self::Multiplexed(channel, request) => channel
                .respond(request, message)
                .await
                .map_err(io::Error::other),
            Self::Delegated(channel, request) => channel
                .respond(request, message)
                .await
                .map_err(io::Error::other),
        }
    }
}

impl Service {
    async fn gauges(&self) -> Value {
        json!({
            "jobs": self.jobs.reap().await,
            "status_watchers": self.writer.status_watchers(),
            "connections": self.connections.count.load(std::sync::atomic::Ordering::Acquire),
        })
    }
    async fn with_peer<T>(
        &self,
        peer: Option<PeerCredentials>,
        helpers: bool,
        origin: &str,
        mut check: impl FnMut(ManagedRoots<'_>, &[identity::HelperRoot]) -> Result<T, ErrorRecord>,
    ) -> Result<T, ErrorRecord> {
        let sample = if let Some(peer) = peer {
            let inspect = move || identity::inspect_ancestry(peer, &NativeProcessInspector);
            let task = tokio::task::spawn_blocking(inspect);
            Some(task.await.map_err(|e| error("internal", e.to_string()))?)
        } else {
            None
        };
        let mut lookup = identity::PeerLookup::new(sample.as_ref());
        loop {
            let roots = self.current_roots(&lookup.pids).await?;
            let helpers = if helpers {
                framework::roots(self).await?
            } else {
                Arc::default()
            };
            let mut managed = scope(origin, self.uid, &roots);
            managed.lookup = Some(&lookup);
            let result = check(managed, &helpers);
            if !lookup.retry() {
                return result;
            }
        }
    }
    async fn verify(
        &self,
        peer: PeerCredentials,
        origin: &str,
        helpers: bool,
    ) -> Result<VerifiedCaller, ErrorRecord> {
        self.with_peer(Some(peer), helpers, origin, |managed, helpers| {
            identity::verify_local_with_helpers(peer, &NativeProcessInspector, &managed, helpers)
                .map_err(|e| error(e.code(), e.to_string()))
        })
        .await
    }
    async fn revalidate(
        &self,
        caller: &mut VerifiedCaller,
        check: CallerCheck,
    ) -> Result<(), ErrorRecord> {
        let helpers = !matches!(check, CallerCheck::Local);
        let peer = caller.evidence().ok().map(|e| e.peer);
        self.with_peer(peer, helpers, &self.host, |managed, helpers| {
            let inspector = &NativeProcessInspector;
            match check {
                CallerCheck::Local => caller.revalidate(inspector, &managed),
                CallerCheck::Helpers => {
                    caller.revalidate_with_helpers(inspector, &managed, helpers)
                }
                CallerCheck::Mutation => caller.admit_with_helpers(inspector, &managed, helpers),
            }
            .map_err(|e| error(e.code(), e.to_string()))
        })
        .await
    }
    async fn current_roots(&self, pids: &[u32]) -> Result<Vec<ManagedRoot>, ErrorRecord> {
        self.current_roots_checked(pids, || async { Ok(()) }).await
    }
    async fn current_roots_checked<F, Fut>(
        &self,
        pids: &[u32],
        mut after_read: F,
    ) -> Result<Vec<ManagedRoot>, ErrorRecord>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<(), ErrorRecord>>,
    {
        if let Some(context) = &self.units {
            let deadline = tokio::time::Instant::now() + OWNERSHIP_DEADLINE;
            loop {
                if let Some(roots) = self.stable_roots(context, pids, &mut after_read).await? {
                    return Ok(roots);
                }
                let now = tokio::time::Instant::now();
                if now >= deadline {
                    break;
                }
                tokio::time::sleep_until(deadline.min(now + OWNERSHIP_PAUSE)).await;
            }
            let mut failure = error(
                "service_unavailable",
                "Launch ownership is changing during service reconciliation; retry when the service has a stable snapshot.",
            );
            failure.details = json!({"stage":"reconciliation","reason":"launch_ownership_changing","retryable":true});
            failure.hint = Some("Retry after service reconciliation completes.".into());
            Err(failure)
        } else {
            self.roots
                .read()
                .map(|roots| roots.clone())
                .map_err(|_| error("internal", "launch roots unavailable"))
        }
    }
    async fn stable_roots<F, Fut>(
        &self,
        context: &units::Context,
        pids: &[u32],
        after_read: &mut F,
    ) -> Result<Option<Vec<ManagedRoot>>, ErrorRecord>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<(), ErrorRecord>>,
    {
        let mut authority = context.authority.lock().await;
        let revision = self.units_revision().await?;
        if let Some((_, _, roots)) = authority
            .as_ref()
            .filter(|(saved, key, _)| *saved == revision && key == pids)
        {
            return Ok(Some(roots.clone()));
        }
        let launcher = context.launcher.clone();
        let query = airship_engine::units::RootQuery::Pids(pids.to_vec());
        let roots = tokio::task::spawn_blocking(move || launcher.verification_roots(query))
            .await
            .map_err(|failure| error("internal", failure.to_string()))?
            .map_err(storage_error)?;
        after_read().await?;
        if self.units_revision().await? != revision {
            return Ok(None);
        }
        *authority = Some((revision, pids.to_vec(), roots.clone()));
        Ok(Some(roots))
    }
    async fn units_revision(&self) -> Result<u64, ErrorRecord> {
        match self.writer.submit(DbRequest::UnitsRevision).await {
            Ok(DbReply::UnitsRevision(revision)) => Ok(revision.units),
            Ok(_) => Err(error("internal", "unexpected authority revision")),
            Err(failure) => Err(storage_error(failure)),
        }
    }
    async fn status(&self) -> Result<Status, ErrorRecord> {
        delivery::reconcile_all(self).await?;
        self.read_status().await
    }
}

fn flag(invocation: &Invocation, name: &str) -> bool {
    invocation
        .arguments
        .get(name)
        .and_then(Value::as_bool)
        .unwrap_or(false)
}
fn dry_run(invocation: &Invocation) -> bool {
    invocation.options.get("dry_run") == Some(&Value::Bool(true))
}
fn positive(invocation: &Invocation, name: &str, default: usize) -> Result<usize, ErrorRecord> {
    match invocation
        .arguments
        .get(name)
        .filter(|value| !value.is_null())
    {
        None => Ok(default),
        Some(value) => value
            .as_u64()
            .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
            .and_then(|value| usize::try_from(value).ok())
            .filter(|value| *value > 0)
            .ok_or_else(|| error("invalid_value", format!("{name} must be positive"))),
    }
}

fn text<'a>(invocation: &'a Invocation, name: &str) -> &'a str {
    invocation
        .arguments
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn read_authorization(caller: &VerifiedCaller) -> Authorization {
    Authorization::public_view(caller)
}

struct Receipt {
    operation: OperationId,
    cursor: Cursor,
    shutdown: bool,
    job: Option<String>,
    policy: Option<(String, String)>,
    delivery: Option<String>,
    delivery_async: bool,
}

type DispatchResult = Result<(Value, Option<Receipt>), ErrorRecord>;
type ReplyResult = Result<DispatchReply, ErrorRecord>;

struct DispatchReply {
    data: Value,
    receipt: Option<Receipt>,
    warnings: Vec<airship_protocol::public::Warning>,
    failure: Option<ErrorRecord>,
}

impl DispatchReply {
    fn from_result(result: DispatchResult) -> ReplyResult {
        match result {
            Ok((data, receipt)) => Ok(Self {
                data,
                receipt,
                warnings: Vec::new(),
                failure: None,
            }),
            Err(failure) if failure.details.get("report").is_some() => Ok(Self {
                data: failure.details["report"].clone(),
                receipt: None,
                warnings: Vec::new(),
                failure: Some(failure),
            }),
            Err(failure) => Err(failure),
        }
    }
}

#[cfg(test)]
mod tests;
