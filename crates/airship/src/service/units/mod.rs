mod resolution;
pub(super) use resolution::adoption_spec;
use resolution::resolve;
pub(super) mod briefs;
mod commands;
pub use commands::dispatch;
pub(super) use commands::dispatch_settled;
use commands::launch_id;
mod accounts;
use accounts::account_switch;
mod jobs;
pub(super) use jobs::execute_job;
pub use jobs::run_job;
use jobs::runnable;
use jobs::unused_native_session;
pub(super) mod lanes;
mod list;
mod reconciliation;
pub(super) mod settle;
pub use reconciliation::reconcile;
#[cfg(test)]
use reconciliation::{Pace, Urgency, urgency};

use super::*;
use airship_engine::{
    host::tmux::{Client, Hosting, Socket},
    runtimes::{
        LaunchSpec, Runtime,
        claude::{Capabilities, Claude, EffortSource},
    },
    units::{self, Begin, Launcher, Prepared, Reply, Request, Snapshot, Spec},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    io::Read,
    path::PathBuf,
    sync::RwLock,
};

type Authority = (u64, Vec<u32>, Vec<ManagedRoot>);

pub struct Context {
    pub observers: super::observations::Observers,
    pub launcher: Launcher,
    pub framework: String,
    pub gate: Arc<tokio::sync::Mutex<()>>,
    pub(super) signing_out: std::sync::Mutex<BTreeSet<String>>,
    pub move_input_gate: Arc<tokio::sync::Mutex<()>>,
    pub inputs: super::delivery::Inputs,
    pub lane_passes: lanes::Passes,
    pub held: super::delivery::Held,
    pub(super) finished: std::sync::Mutex<settle::Checked>,
    reconciled: std::sync::Mutex<reconciliation::Pace>,
    audit: Arc<std::sync::Mutex<super::audit::Stable>>,
    pub(super) authority: tokio::sync::Mutex<Option<Authority>>,
    snapshot: tokio::sync::Mutex<Option<(u64, Arc<Snapshot>)>>,
    list: RwLock<list::Cache>,
    pub runtimes: BTreeMap<String, Arc<dyn Runtime + Send + Sync>>,
    pub read_adapters: BTreeMap<String, airship_engine::runtimes::ReadAdapter>,
}
pub(super) fn live_conversation_changed() -> ErrorRecord {
    error(
        "busy",
        "The live conversation changed. Review the session again.",
    )
}

fn pending_settings_restart() -> ErrorRecord {
    error("busy", "Review pending settings before restarting.")
}

fn unit_error(failure: storage::Error) -> ErrorRecord {
    match failure {
        storage::Error::Stop { step, cause } => {
            let diagnostic = match cause.as_ref() {
                storage::Error::Io(error) if error.kind() != io::ErrorKind::TimedOut => {
                    Some(error.to_string())
                }
                _ => None,
            };
            let mut record = unit_error(*cause);
            if let Some(diagnostic) = diagnostic {
                record.message = diagnostic;
            }
            record.message = format!("Stop failed while {step}: {}", record.message);
            record
        }
        storage::Error::InvalidRequest("unit_moving") => error(
            "unit_moving",
            "unit is leased by a move; inspect move ls before retrying",
        ),
        storage::Error::InvalidRequest("unit_exists") => {
            error("already_exists", "unit name is already in use")
        }
        storage::Error::InvalidRequest("no_capacity") => {
            error("no_capacity", "host has no available reservation")
        }
        storage::Error::InvalidRequest("pending_settings") => pending_settings_restart(),
        storage::Error::InvalidRequest("lanes_running") => {
            error("confirmation_required", "repeat with --with-lanes")
        }
        storage::Error::InvalidRequest("owner_stopping") => {
            error("busy", "the launching unit is stopping")
        }
        storage::Error::InvalidRequest("conversation_unbound") => error(
            "busy",
            "the assigned conversation has no verified native transcript to resume; the current launch and queued input are preserved",
        ),
        storage::Error::NotFound => error("unit_not_found", "unit was not found"),
        storage::Error::Io(error) if error.kind() == io::ErrorKind::TimedOut => super::error(
            "busy",
            format!("unit tree termination is unconfirmed: {error}; its reservation remains held"),
        ),
        storage::Error::InvalidRequest("stop_unconfirmed") => error(
            "busy",
            "unit tree termination is unconfirmed; its reservation remains held",
        ),
        storage::Error::RevisionChanged => error(
            "busy",
            "unit lifecycle evidence is incomplete; inspect the unit before retrying",
        ),
        failure => storage_error(failure),
    }
}
pub(super) fn raw_config(home: &Path) -> Result<Value, ErrorRecord> {
    let path = if home.join("config.json").exists() {
        home.join("config.json")
    } else {
        home.join("host.json")
    };
    if !path.exists() {
        return Ok(json!({}));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(1_048_577).read_to_end(&mut bytes))
        .map_err(|failure| error("config_invalid", failure.to_string()))?;
    if bytes.len() > 1024 * 1024 {
        return Err(error("config_invalid", "configuration exceeds 1 MiB"));
    }
    let raw: Value = serde_json::from_slice(&bytes)
        .map_err(|failure| error("config_invalid", failure.to_string()))?;
    if raw["schema"] == "airship/host/v1" {
        let mut settings = raw["settings"].clone();
        let host = raw["self"]
            .as_str()
            .ok_or_else(|| error("config_invalid", "missing self"))?;
        settings["hosts"][host] = raw["host"].clone();
        Ok(settings)
    } else {
        Ok(raw)
    }
}
pub(super) fn executable(name: &str) -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|path| path.is_absolute())
        .map(|path| path.join(name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("/usr/bin").join(name))
}
pub fn initialize(
    paths: Paths,
    writer: Arc<Writer>,
    roots: Arc<RwLock<Vec<ManagedRoot>>>,
    framework: String,
) -> Result<Context, ErrorRecord> {
    let raw = raw_config(paths.home())?;
    let selected = match std::env::var("AIRSHIP_TMUX_SOCKET") {
        Ok(selected) => Some(selected),
        Err(std::env::VarError::NotPresent) => {
            match raw.get("tmux").and_then(|value| value.get("socket")) {
                Some(value) => Some(
                    value
                        .as_str()
                        .ok_or_else(|| error("config_invalid", "tmux.socket must be a string"))?
                        .to_owned(),
                ),
                None => None,
            }
        }
        Err(failure) => return Err(error("config_invalid", failure.to_string())),
    };
    let socket = if let Some(selected) = selected {
        if selected.starts_with('/') {
            Socket::Path(selected.into())
        } else {
            Socket::Name(selected)
        }
    } else {
        let default = PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".airship");
        if default.canonicalize().ok().as_deref() == Some(paths.home()) {
            Socket::Name("airship".into())
        } else {
            Socket::Name(units::socket_name(&paths))
        }
    };
    let environment: BTreeMap<OsString, OsString> = [
        "HOME",
        "PATH",
        "USER",
        "LOGNAME",
        "LANG",
        "LC_ALL",
        "TERM",
        "TMPDIR",
        "TMUX_TMPDIR",
        "AIRSHIP_TEST_NO_SERVICES",
    ]
    .iter()
    .filter_map(|key| std::env::var_os(key).map(|value| ((*key).into(), value)))
    .chain(std::iter::once((
        "AIRSHIP_HOME".into(),
        paths.home().as_os_str().into(),
    )))
    .collect();
    let registered = airship_engine::install::registered_hosting(&paths, socket.clone())
        .map_err(storage_error)?;
    let client = Client::new(executable("tmux"), socket, environment)
        .map_err(|failure| error("config_invalid", failure.to_string()))?;
    let server = if let Some(manager) = registered {
        client.managed_with_hosting(Hosting::Registered(manager.owner), Arc::new(manager))
    } else {
        client.managed(Hosting::Unregistered)
    };
    let server = server.with_supervisors(paths.clone());
    let server = server.with_hosting(
        Hosting::Unregistered,
        Arc::new(airship_engine::server::ManagedHosting {
            base: server.clone(),
            writer: writer.clone(),
            uid: std::fs::metadata(paths.home())
                .map_err(|failure| error("internal", failure.to_string()))?
                .uid(),
        }),
    );
    let adapter = Claude {
        capabilities: Capabilities::default(),
        efforts: Vec::new(),
        effort_source: EffortSource::Explicit,
        hook_command: vec![
            std::env::current_exe()
                .map_err(|failure| error("internal", failure.to_string()))?
                .display()
                .to_string(),
            "hook".into(),
            "claude".into(),
        ],
        statusline_settings: Value::Null,
    };
    let runtimes: BTreeMap<String, Arc<dyn Runtime + Send + Sync>> = BTreeMap::from([
        (
            "antigravity".into(),
            Arc::new(airship_engine::runtimes::antigravity::Antigravity)
                as Arc<dyn Runtime + Send + Sync>,
        ),
        (
            "stub".into(),
            Arc::new(airship_engine::runtimes::stub::Stub {
                executable: std::env::current_exe()
                    .map_err(|failure| error("internal", failure.to_string()))?,
            }) as Arc<dyn Runtime + Send + Sync>,
        ),
        (
            "claude".into(),
            Arc::new(adapter.clone()) as Arc<dyn Runtime + Send + Sync>,
        ),
        (
            "codex".into(),
            Arc::new(airship_engine::runtimes::codex::Codex::default())
                as Arc<dyn Runtime + Send + Sync>,
        ),
    ]);
    Ok(Context {
        launcher: Launcher {
            writer,
            paths,
            server,
            roots,
        },
        framework,
        observers: Default::default(),
        gate: Arc::new(tokio::sync::Mutex::new(())),
        signing_out: Default::default(),
        move_input_gate: Default::default(),
        inputs: Default::default(),
        lane_passes: Default::default(),
        held: Default::default(),
        finished: Default::default(),
        reconciled: Default::default(),
        audit: Default::default(),
        authority: Default::default(),
        snapshot: Default::default(),
        list: Default::default(),
        runtimes,
        read_adapters: BTreeMap::from([
            (
                "antigravity".into(),
                airship_engine::runtimes::ReadAdapter::Antigravity,
            ),
            (
                "claude".into(),
                airship_engine::runtimes::ReadAdapter::Claude,
            ),
            ("stub".into(), airship_engine::runtimes::ReadAdapter::Claude),
            ("codex".into(), airship_engine::runtimes::ReadAdapter::Codex),
        ]),
    })
}
pub(super) async fn cached(service: &Service) -> Option<Arc<Snapshot>> {
    let cached = service.units.as_ref()?.snapshot.lock().await;
    cached.as_ref().map(|(_, snapshot)| snapshot.clone())
}

pub(super) async fn snapshot(service: &Service) -> Result<Arc<Snapshot>, ErrorRecord> {
    let Some(context) = service.units.as_ref() else {
        return read_snapshot(service).await;
    };
    let mut cached = context.snapshot.lock().await;
    let revision = revision(service).await?.units;
    if let Some((_, snapshot)) = cached.as_ref().filter(|(saved, _)| *saved == revision) {
        return Ok(snapshot.clone());
    }
    let snapshot = read_snapshot(service).await?;
    *cached = Some((revision, snapshot.clone()));
    Ok(snapshot)
}

async fn read_snapshot(service: &Service) -> Result<Arc<Snapshot>, ErrorRecord> {
    match units::request(&service.writer, Request::Read)
        .await
        .map_err(unit_error)?
    {
        Reply::Snapshot(snapshot) => Ok(snapshot),
        _ => Err(error("internal", "unexpected unit snapshot")),
    }
}

pub(crate) use units::Selection;

pub(crate) async fn select(
    service: &Service,
    query: Selection,
) -> Result<Vec<units::Unit>, ErrorRecord> {
    match units::request(&service.writer, Request::Select(query))
        .await
        .map_err(unit_error)?
    {
        Reply::Selected(rows) => Ok(rows),
        _ => Err(error("internal", "unexpected unit selection")),
    }
}

pub(crate) async fn by_id(service: &Service, id: &str) -> Result<Option<units::Unit>, ErrorRecord> {
    Ok(select(service, Selection::Ids(vec![id.into()]))
        .await?
        .pop())
}

pub(super) async fn launch_record(
    service: &Service,
    unit: &str,
    launch: &str,
) -> Result<Box<units::LaunchRecord>, ErrorRecord> {
    let request = Request::Launch {
        unit: unit.into(),
        launch: launch.into(),
    };
    match units::request(&service.writer, request)
        .await
        .map_err(unit_error)?
    {
        Reply::Launch(record) => Ok(record),
        _ => Err(error("internal", "unexpected unit launch")),
    }
}

pub(super) async fn history(
    service: &Service,
    key: Option<&str>,
) -> Result<Vec<units::History>, ErrorRecord> {
    match units::request(&service.writer, Request::History(key.map(String::from)))
        .await
        .map_err(unit_error)?
    {
        Reply::History(rows) => Ok(rows),
        _ => Err(error("internal", "unexpected unit history")),
    }
}

pub(super) async fn history_usage(
    service: &Service,
    key: Option<&str>,
) -> Result<Vec<units::History>, ErrorRecord> {
    let rows = airship_engine::sessions::request(
        &service.writer,
        airship_engine::sessions::Request::HistoryUsage {
            key: key.map(String::from),
        },
    )
    .await
    .map_err(unit_error)?;
    serde_json::from_value(rows).map_err(|failure| error("internal", failure.to_string()))
}

pub(super) async fn background_revision(service: &Service) -> Result<u64, ErrorRecord> {
    Ok(revision(service).await?.all)
}

pub(super) async fn revision(service: &Service) -> Result<storage::Revision, ErrorRecord> {
    if let Some(revision) = service.writer.completed_revision() {
        return Ok(revision);
    }
    match service
        .writer
        .submit(DbRequest::UnitsRevision)
        .await
        .map_err(unit_error)?
    {
        DbReply::UnitsRevision(revision) => Ok(revision),
        _ => Err(error("internal", "unexpected unit revision reply")),
    }
}

pub(super) async fn view(service: &Service) -> Result<units::view::Snapshot, ErrorRecord> {
    match units::request(&service.writer, Request::View)
        .await
        .map_err(unit_error)?
    {
        Reply::View(view) => Ok(view),
        _ => Err(error("internal", "unexpected unit view")),
    }
}

pub(super) async fn public_view(
    service: &Service,
    host_framework: &Value,
    mut view: units::view::Snapshot,
) -> Result<(Vec<Value>, Vec<Value>), ErrorRecord> {
    let rows = view
        .units
        .iter_mut()
        .map(|row| (&row.unit, Row::Status(row.value.take())));
    Ok((
        public_rows(service, host_framework, rows).await?,
        view.history,
    ))
}

pub(super) async fn public_shared_view(
    service: &Service,
    host_framework: &Value,
    view: Arc<units::view::Snapshot>,
) -> Result<(Vec<Value>, Vec<Value>), ErrorRecord> {
    let rows = view
        .units
        .iter()
        .map(|row| (&row.unit, Row::Status(row.value.clone())));
    Ok((
        public_rows(service, host_framework, rows).await?,
        view.history.clone(),
    ))
}

enum Row {
    Status(Value),
    List(Value),
}

async fn public_rows<'a>(
    service: &Service,
    host_framework: &Value,
    rows: impl ExactSizeIterator<Item = (&'a units::Unit, Row)> + Send,
) -> Result<Vec<Value>, ErrorRecord> {
    if rows.len() == 0 {
        return Ok(Vec::new());
    }
    let records = match airship_engine::moves::request(
        &service.writer,
        airship_engine::moves::Request::List { active_only: false },
    )
    .await
    .map_err(storage_error)?
    {
        airship_engine::moves::Reply::Records(records) => records,
        _ => return Err(error("internal", "unexpected move view")),
    };
    let mut frameworks = session_cmds::FrameworkRows::default();
    let mut values = Vec::with_capacity(rows.len());
    let mut has_lanes = false;
    for (unit, prepared) in rows {
        has_lanes |= unit.spec.role == "lane";
        let at = now();
        let mut value = match prepared {
            Row::Status(mut value) => {
                super::lane_run::decorate(service, unit, &mut value)?;
                value
            }
            Row::List(value) => value,
        };
        super::moves::decorate_records(unit, &mut value, &records);
        frameworks.add(service, host_framework, unit, values.len());
        value["framework"] = Value::Null;
        decorate_capabilities(service, unit, &mut value);
        airship_engine::delivery::mark_waiting(&mut value, at);
        values.push(value);
    }
    frameworks
        .apply(service, host_framework, &mut values)
        .await?;
    if has_lanes {
        let askers = settle::askers(service).await?;
        for lane in values.iter_mut().filter(|value| value["role"] == "lane") {
            settle::decorate(service, lane, &askers)?;
        }
    }
    Ok(values)
}

pub(super) fn decorate_capabilities(service: &Service, unit: &units::Unit, value: &mut Value) {
    value["caps"]["auto"] = value["caps"]["refresh"].clone();
    if let Some(adapter) = service
        .units
        .as_ref()
        .and_then(|context| context.read_adapters.get(&unit.spec.runtime))
    {
        if value["caps"]["refresh"] == true
            && let Some(reason) = adapter.refresh_unavailable()
        {
            value["caps"]["refresh"] = json!(false);
            value["caps_reason"] = json!(reason);
        }
        value["attachment_support"] = adapter.attachment_support();
    }
}

fn target<'a>(service: &Service, target: &'a str) -> Result<&'a str, ErrorRecord> {
    if let Some((host, name)) = target.split_once(':') {
        if host != service.host {
            return Err(error(
                "host_not_found",
                "requested host is not this service",
            ));
        }
        Ok(name)
    } else {
        Ok(target)
    }
}
fn option(invocation: &Invocation, key: &str) -> Option<String> {
    invocation
        .arguments
        .get(key)
        .and_then(Value::as_str)
        .map(String::from)
}
pub(super) fn rank(mode: &str) -> Option<u8> {
    match mode {
        "ask" => Some(0),
        "auto" => Some(1),
        "unattended" => Some(2),
        _ => None,
    }
}
struct ResolverAuthority {
    delegated: bool,
    launcher: Launcher,
    scope: identity::CallbackScope,
    restrictions: identity::Restrictions,
    job_id: String,
    cancelled: watch::Receiver<bool>,
}
struct ResolvedStart {
    workspace: Option<units::worktree::Request>,
    spec: Spec,
    name: Option<String>,
    framework: airship_engine::framework::Framework,
    brief_context: Value,
    role: String,
}
pub(super) async fn served_unit(
    service: &Service,
    caller: &VerifiedCaller,
) -> Result<Option<identity::ServedUnit>, ErrorRecord> {
    let Principal::Unit {
        unit_id, launch_id, ..
    } = caller.principal()
    else {
        return Ok(None);
    };
    if matches!(
        caller.verification_evidence(),
        identity::VerificationEvidence::Delegated(_)
    ) {
        return caller
            .delegated_served_unit()
            .cloned()
            .map(Some)
            .map_err(|failure| error(failure.code(), failure.to_string()));
    }
    let unit = snapshot(service)
        .await?
        .units
        .iter()
        .find(|unit| &unit.id == unit_id && &unit.launch_id == launch_id && unit.closed.is_none())
        .cloned()
        .ok_or_else(|| error("caller_unverified", "served unit unavailable"))?;
    Ok(Some(identity::ServedUnit {
        origin_host: None,
        unit_id: unit.id,
        launch_id: unit.launch_id,
        parent: unit.spec.parent,
    }))
}

pub(crate) async fn caller_name(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
) -> Result<Option<String>, ErrorRecord> {
    let Principal::Unit { unit_id, .. } = caller.principal() else {
        return Ok(None);
    };
    if matches!(
        caller.verification_evidence(),
        identity::VerificationEvidence::Delegated(_)
    ) {
        return Ok(invocation
            .options
            .get("caller_name")
            .and_then(Value::as_str)
            .map(String::from));
    }
    Ok(snapshot(service)
        .await?
        .units
        .iter()
        .find(|unit| &unit.id == unit_id)
        .map(|unit| unit.name.clone()))
}

pub(super) async fn receipt(service: &Service, id: String) -> Result<Receipt, ErrorRecord> {
    let status = service.status().await?;
    Ok(Receipt {
        operation: OperationId::try_from(id)
            .map_err(|failure| error("internal", failure.to_string()))?,
        cursor: cursor(status.cursor),
        shutdown: false,
        job: None,
        policy: None,
        delivery: None,
        delivery_async: false,
    })
}

pub(super) struct ConfiguredRuntime {
    pub(super) runtime: Arc<dyn Runtime + Send + Sync>,
    pub(super) limits: Value,
}
impl airship_engine::runtimes::RuntimeRead for ConfiguredRuntime {
    fn capabilities(&self) -> BTreeSet<String> {
        self.runtime.capabilities()
    }
    fn read_adapter(&self) -> airship_engine::runtimes::ReadAdapter {
        self.runtime.read_adapter()
    }
}
impl Runtime for ConfiguredRuntime {
    fn launch(
        &self,
        spec: &LaunchSpec,
    ) -> Result<airship_engine::runtimes::LaunchPlan, airship_engine::runtimes::AdapterError> {
        self.runtime
            .read_adapter()
            .launch_adapter(self.runtime.as_ref(), spec, &self.limits)
    }
    fn resume(
        &self,
        spec: &LaunchSpec,
    ) -> Result<airship_engine::runtimes::LaunchPlan, airship_engine::runtimes::AdapterError> {
        self.runtime
            .read_adapter()
            .launch_adapter(self.runtime.as_ref(), spec, &self.limits)
    }
    fn parse_exec_line(&self, line: &str) -> Option<airship_engine::runtimes::ExecEvent> {
        self.runtime.parse_exec_line(line)
    }
}

pub(super) async fn validate_policy(
    service: &Service,
    unit: &units::Unit,
    spec: &Spec,
    limits: &Value,
) -> Result<(), ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let runtime = context
        .runtimes
        .get(&spec.runtime)
        .ok_or_else(|| error("runtime_not_installed", "runtime adapter unavailable"))?
        .clone();
    let runtime = ConfiguredRuntime {
        runtime,
        limits: limits.clone(),
    };
    let paths = context.launcher.paths.clone();
    let unit = unit.clone();
    let mut spec = spec.clone();
    spec.launch.prompt = None;
    tokio::task::spawn_blocking(move || {
        Prepared::validate(
            &paths,
            &unit.name,
            &unit.launch_id,
            &spec,
            &runtime,
            unit.session_id.is_some(),
        )
    })
    .await
    .map_err(|_| error("internal", "policy validation failed"))?
    .map_err(|failure| error(&failure.code, failure.message))?;
    Ok(())
}

#[cfg(test)]
mod reconciliation_tests;

#[cfg(test)]
#[path = "../units_start_tests.rs"]
pub(super) mod start_tests;

#[cfg(test)]
#[path = "../launch_tests.rs"]
mod launch_tests;

#[cfg(test)]
pub(super) mod completion_tests;

#[cfg(test)]
mod gate_due_tests;

#[cfg(test)]
mod lanes_tests;

#[cfg(test)]
mod settle_tests;

#[cfg(test)]
mod remote_completion_tests;

#[cfg(test)]
mod moved_completion_tests;

#[cfg(test)]
mod completion_cost;
