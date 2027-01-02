mod execution;
use execution::active_framework;
use execution::durable;
use execution::exec;
use execution::finish_execution;
use execution::stage;
mod dependencies;
use dependencies::dependency;
use dependencies::detectors;
use dependencies::extra_dependencies;
use dependencies::repository_dependencies;
use dependencies::shell_quote;
mod rehydration;
use rehydration::provider;
use rehydration::rehydrate;
use rehydration::trusted_rehydrate;

use super::*;
use airship_engine::{
    framework::Framework,
    operations::{RunnerRoute, authorize_runner},
    runtimes::{LaunchPlan, Runtime},
    units::{
        self as engine_units, Unit, step_exec,
        steps::{self, Step},
    },
};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
};

fn option<'a>(invocation: &'a Invocation, key: &str) -> Option<&'a str> {
    invocation.arguments.get(key).and_then(Value::as_str)
}
fn step_error(failure: storage::Error) -> ErrorRecord {
    match failure {
        storage::Error::Refused => error(
            "exec_outside_runner",
            "runner unit, launch or unfinished step does not match",
        ),
        storage::Error::RevisionChanged => error(
            "busy",
            "runner step is changing or its execution outcome is uncertain",
        ),
        storage::Error::InvalidRequest("step_window") => error(
            "busy",
            "the runner's step window could not be opened; its execution outcome is uncertain",
        ),
        storage::Error::InvalidRequest("unit_moving") => {
            error("unit_moving", "runner steps are held by a move")
        }
        failure => storage_error(failure),
    }
}
async fn unit(service: &Service, caller: &VerifiedCaller) -> Result<Unit, ErrorRecord> {
    let Principal::Unit {
        unit_id, launch_id, ..
    } = caller.principal()
    else {
        return Err(error(
            "exec_outside_runner",
            "command requires a verified framework runner",
        ));
    };
    units::snapshot(service)
        .await?
        .units
        .iter()
        .find(|unit| {
            &unit.id == unit_id
                && &unit.launch_id == launch_id
                && unit.closed.is_none()
                && unit.phase == "live"
                && unit.spec.runner.is_some()
                && !engine_units::plain::is_plain(&unit.spec)
        })
        .cloned()
        .ok_or_else(|| error("exec_outside_runner", "runner launch is no longer current"))
}
async fn authorization(
    service: &Service,
    caller: &VerifiedCaller,
) -> Result<Authorization, ErrorRecord> {
    Ok(Authorization::for_caller(caller, false, None)
        .map_err(step_error)?
        .at_policy(framework::policy(service).await?))
}
pub(super) async fn completion(
    service: &Service,
    unit: &Unit,
) -> Result<Option<Value>, ErrorRecord> {
    Ok(read(service, unit, "_finish")
        .await?
        .filter(|step| step.launch_id == unit.launch_id && step.phase == "finished")
        .and_then(|step| step.result)
        .filter(|receipt| receipt["finished"] == true)
        .and_then(|mut receipt| receipt.get_mut("result").map(Value::take)))
}

fn directory(service: &Service, unit: &Unit) -> PathBuf {
    service.home.join("units").join(&unit.name)
}
pub(super) fn marked(service: &Service, name: &str, launch: &str) -> bool {
    !launch.is_empty()
        && fs::read_to_string(service.home.join("units").join(name).join(INTERRUPTED))
            .is_ok_and(|marked| marked == launch)
}
#[derive(Default)]
pub(super) struct Startup {
    checked: Option<u64>,
    pending: std::collections::HashSet<String>,
}
impl Startup {
    pub(super) async fn resume(&mut self, service: &Service) -> bool {
        let revision = service.writer.completed_revision().map(|r| r.units);
        if self.checked.is_some() && (self.pending.is_empty() || self.checked == revision) {
            return false;
        }
        let Ok(saved) = units::snapshot(service).await else {
            return false;
        };
        let mut pending = std::collections::HashSet::new();
        let mut ready = false;
        for unit in &saved.units {
            if unit.closed.is_some()
                || self.checked.is_some() && !self.pending.contains(&unit.launch_id)
                || !marked(service, &unit.name, &unit.launch_id)
            {
                continue;
            }
            if unit.phase == "launch_unknown" {
                pending.insert(unit.launch_id.clone());
            } else {
                ready |= unit.phase == "stopped";
            }
        }
        self.pending = pending;
        self.checked = revision;
        ready
    }
}
pub(super) async fn interrupted(service: &Service, unit: &Unit) -> Result<bool, ErrorRecord> {
    Ok(unit.phase == "stopped"
        && unit.spec.runner.is_some()
        && !engine_units::plain::is_plain(&unit.spec)
        && marked(service, &unit.name, &unit.launch_id)
        && completion(service, unit).await?.is_none())
}
pub(super) fn forget_interruption(service: &Service, unit: &Unit) -> Result<(), ErrorRecord> {
    match fs::remove_file(directory(service, unit).join(INTERRUPTED)) {
        Err(failure) if failure.kind() != io::ErrorKind::NotFound => {
            Err(error("internal", failure.to_string()))
        }
        _ => Ok(()),
    }
}
pub(super) async fn record_published(service: &Service, unit: &Unit) -> Result<bool, ErrorRecord> {
    let Some(result) = published(service, unit)
        .ok()
        .filter(|result| result["launch_id"] == unit.launch_id)
    else {
        return Ok(false);
    };
    record(service, None, unit, result).await.map(|_| true)
}

async fn read(service: &Service, unit: &Unit, key: &str) -> Result<Option<Step>, ErrorRecord> {
    steps::request(
        &service.writer,
        steps::Request::Read {
            unit: unit.id.clone(),
            key: key.into(),
        },
    )
    .await
    .map_err(step_error)
}
fn admit(
    caller: &VerifiedCaller,
    unit: &Unit,
    step: &Step,
    route: RunnerRoute<'_>,
) -> Result<(), ErrorRecord> {
    authorize_runner(caller, &step.authority(), &unit.id, route)
        .map(|_| ())
        .map_err(step_error)
}
struct Intent<'a> {
    key: &'a str,
    runtime: &'a str,
    provider: Option<String>,
    session: String,
    again: bool,
}
async fn begin(
    service: &Service,
    caller: &VerifiedCaller,
    unit: &Unit,
    intent: Intent<'_>,
) -> Result<Step, ErrorRecord> {
    let Intent {
        key,
        runtime,
        provider,
        session,
        again,
    } = intent;
    steps::request(
        &service.writer,
        steps::Request::Begin {
            authorization: authorization(service, caller).await?,
            step: Box::new(Step {
                policy_revision: 0,
                revision: 0,
                unit_id: unit.id.clone(),
                launch_id: unit.launch_id.clone(),
                key: key.into(),
                session_id: session,
                runtime: runtime.into(),
                provider,
                phase: "intent".into(),
                result: None,
                runner: None,
                execution: None,
            }),
            again,
        },
    )
    .await
    .map_err(step_error)?
    .ok_or_else(|| error("internal", "runner intent missing"))
}
async fn transition(
    service: &Service,
    caller: &VerifiedCaller,
    step: &Step,
    phase: &str,
    result: Option<Value>,
) -> Result<Step, ErrorRecord> {
    steps::request(
        &service.writer,
        steps::Request::Transition {
            authorization: authorization(service, caller).await?,
            unit: step.unit_id.clone(),
            launch: step.launch_id.clone(),
            key: step.key.clone(),
            revision: step.revision,
            phase: phase.into(),
            result,
        },
    )
    .await
    .map_err(step_error)?
    .ok_or_else(|| error("internal", "runner transition missing"))
}
pub(super) async fn dispatch(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
) -> DispatchResult {
    if invocation.command == CommandId::InternalProviderExec && option(invocation, "key").is_none()
    {
        return runtime_cmds::providers(service, caller, invocation, None, None).await;
    }
    let unit = unit(service, caller).await?;
    super::moves::runner_hold(service, &unit).await?;
    if invocation.options["dry_run"] == true {
        return Ok((
            json!({"unit":unit.name,"dry_run":true,"command":invocation.command.wire()}),
            None,
        ));
    }
    let result = match invocation.command {
        CommandId::Exec => exec(service, caller, invocation, &unit).await?,
        CommandId::InternalFinish => finish(service, caller, invocation, &unit).await?,
        CommandId::InternalRehydrate => rehydrate(service, caller, invocation, &unit).await?,
        CommandId::InternalProviderExec => provider(service, caller, invocation, &unit).await?,
        _ => return Err(ErrorRecord::not_implemented(invocation.command.wire())),
    };
    Ok((result, None))
}

async fn finish(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
    unit: &Unit,
) -> Result<Value, ErrorRecord> {
    if caller.restrictions().read_only
        || text(invocation, "unit") != unit.id
            && text(invocation, "unit") != unit.name
            && text(invocation, "unit") != format!("{}:{}", unit.host, unit.name)
    {
        return Err(error(
            "exec_outside_runner",
            "finish target must be the caller's own runner",
        ));
    }
    let prior = read(service, unit, "_finish").await?;
    if let Some(saved) = &prior
        && saved.phase == "finished"
        && saved.launch_id == unit.launch_id
    {
        return saved
            .result
            .clone()
            .ok_or_else(|| error("internal", "finish receipt missing"));
    }
    let result = published(service, unit)?;
    let replacement = prior.is_some_and(|step| step.launch_id != unit.launch_id);
    if (replacement || result.get("launch_id").is_some()) && result["launch_id"] != unit.launch_id {
        return Err(error(
            "exec_outside_runner",
            "finish belongs to a stale launch",
        ));
    }
    let authorization = authorization(service, caller).await?;
    record(service, Some(authorization), unit, result).await
}

fn published(service: &Service, unit: &Unit) -> Result<Value, ErrorRecord> {
    let mut bytes = Vec::new();
    fs::File::open(directory(service, unit).join("result.json"))
        .and_then(|file| file.take(1024 * 1024 + 1).read_to_end(&mut bytes))
        .map_err(|failure| error("invalid_value", failure.to_string()))?;
    if bytes.len() > 1024 * 1024 {
        return Err(error("content_too_large", "runner result exceeds 1 MiB"));
    }
    let result: Value = serde_json::from_slice(&bytes)
        .map_err(|failure| error("invalid_value", failure.to_string()))?;
    if !result.is_object()
        || !matches!(
            result["status"].as_str(),
            Some("ok" | "done" | "failed" | "blocked")
        )
    {
        return Err(error(
            "invalid_value",
            "runner result requires a recognized status",
        ));
    }
    Ok(result)
}

async fn record(
    service: &Service,
    authorization: Option<Authorization>,
    unit: &Unit,
    result: Value,
) -> Result<Value, ErrorRecord> {
    steps::request(
        &service.writer,
        steps::Request::Finish {
            authorization,
            unit: unit.id.clone(),
            launch: unit.launch_id.clone(),
            receipt: json!({"unit":unit.name,"finished":true,"result":result}),
        },
    )
    .await
    .map_err(step_error)?
    .and_then(|step| step.result)
    .ok_or_else(|| error("internal", "finish receipt missing"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Dependency {
    directory: PathBuf,
    argv: Vec<String>,
}
#[cfg(test)]
mod tests;
