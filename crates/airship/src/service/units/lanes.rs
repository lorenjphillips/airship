use super::*;
use crate::async_util::join_all;
use units::{LaneNotes, Unit, lineage};

const HOST_WAIT: Duration = Duration::from_secs(3);
const STOP_WAIT: Duration = Duration::from_secs(20);
const PASSES: usize = 8;
pub(super) const RUNNING: &str = "Still running: this stop was accepted without --with-lanes.";

type Remote = (Vec<(String, String, String)>, Vec<String>);
type Outcome = Result<Value, ErrorRecord>;

#[derive(Default)]
pub struct Passes(std::sync::Mutex<BTreeMap<String, Pass>>);

#[derive(Default)]
struct Pass {
    turn: Arc<tokio::sync::Mutex<()>>,
    outcome: Option<Value>,
}

impl Passes {
    fn update<T>(
        &self,
        change: impl FnOnce(&mut BTreeMap<String, Pass>) -> T,
    ) -> Result<T, ErrorRecord> {
        let mut passes = self
            .0
            .lock()
            .map_err(|_| error("internal", "lane stop records unavailable"))?;
        Ok(change(&mut passes))
    }

    fn outcome(&self, operation: &str) -> Result<Option<Value>, ErrorRecord> {
        self.update(|passes| passes.get(operation)?.outcome.clone())
    }

    pub(super) fn finish(&self, operation: &str) -> Result<(), ErrorRecord> {
        self.update(|passes| passes.remove(operation)).map(|_| ())
    }
}

pub(in crate::service) fn records_owner(command: CommandId) -> bool {
    matches!(
        command,
        CommandId::Start | CommandId::Lane | CommandId::LaneRun | CommandId::HistoryResume
    )
}

pub(in crate::service) async fn caller_parent(
    service: &Service,
    caller: &VerifiedCaller,
) -> Result<Option<String>, ErrorRecord> {
    Ok(served_unit(service, caller)
        .await?
        .map(|unit| match &unit.origin_host {
            Some(origin) if origin != &service.host => format!("{origin}:{}", unit.unit_id),
            _ => unit.unit_id,
        }))
}

pub(super) async fn admit_depth(
    service: &Service,
    caller: &VerifiedCaller,
    spec: &Spec,
) -> Result<(), ErrorRecord> {
    if spec.role != "lane" {
        return Ok(());
    }
    let parent = spec.parent.as_deref();
    let above = if parent.is_some_and(|parent| parent.contains(':')) {
        u64::from(caller.restrictions().oneshot)
    } else {
        lineage::lane_depth(&snapshot(service).await?.units, parent)
    };
    let limit = &raw_config(&service.home)?["lanes"]["max_depth"];
    let limit = limit.as_u64().unwrap_or(1);
    if above >= limit {
        let reason = format!("lanes may nest {limit} deep below an orchestrator (lanes.max_depth)");
        return Err(error("role_refused", reason));
    }
    Ok(())
}

pub(in crate::service) fn targeting(command: CommandId, target: &str) -> Invocation {
    Invocation {
        command,
        arguments: serde_json::Map::from_iter([("target".into(), json!(target))]),
        options: Default::default(),
    }
}

async fn remote(service: &Service, owner: &Unit) -> Result<Remote, ErrorRecord> {
    let (mut lanes, mut unreachable) = Remote::default();
    let hosts = Config::load(&service.home)?.hosts;
    let queries = hosts
        .into_iter()
        .filter(|host| host != &service.host)
        .map(|host| async move {
            let query = async {
                let mut caller = super::super::session_cmds::service_caller(service)?;
                let mut list = targeting(CommandId::Ls, "");
                list.arguments.clear();
                super::super::config::remote(service, &mut caller, list, &host, None).await
            };
            let answer = tokio::time::timeout(HOST_WAIT, query).await;
            (host, answer)
        });
    for (host, answer) in join_all(queries).await {
        let Ok(Ok(data)) = answer else {
            unreachable.push(host);
            continue;
        };
        for lane in data["units"].as_array().into_iter().flatten() {
            if lane["owner"].as_str().map(lineage::unit_id) == Some(&owner.id)
                && lane["role"] == "lane"
                && lane["phase"] != "stopped"
                && let (Some(id), Some(name)) = (lane["unit_id"].as_str(), lane["name"].as_str())
            {
                lanes.push((host.clone(), id.into(), name.into()));
            }
        }
    }
    Ok((lanes, unreachable))
}

pub(super) fn may_own_lanes(unit: &Unit) -> bool {
    unit.spec.role != "lane" && unit.spec.runner.is_none()
}

pub(super) async fn preview(service: &Service, invocation: &Invocation) -> Outcome {
    let dry_run = invocation.options.get("dry_run") == Some(&Value::Bool(true));
    let stops = matches!(invocation.command, CommandId::Stop | CommandId::Close);
    if !stops || (flag(invocation, "with_lanes") && !dry_run) {
        return Ok(Value::Null);
    }
    let units = &snapshot(service).await?.units;
    let Some(owner) = units::resolve_target(units, target(service, text(invocation, "target"))?)
        .filter(|unit| unit.closed.is_none())
    else {
        return Ok(Value::Null);
    };
    let mut lanes: Vec<_> = lineage::running(units, &owner.id)
        .iter()
        .map(|lane| format!("{}:{}", lane.host, lane.name))
        .collect();
    let (remote, unreachable) = if may_own_lanes(owner) {
        remote(service, owner).await?
    } else {
        Remote::default()
    };
    for (host, _, name) in remote {
        lanes.push(format!("{host}:{name}"));
    }
    let report = json!({"running_lanes":lanes.len(),"lanes":lanes,"unreachable_hosts":unreachable});
    if lanes.is_empty() || dry_run {
        return Ok(report);
    }
    let noun = if lanes.len() == 1 { "lane" } else { "lanes" };
    let count = format!("This also closes {} running {noun}", lanes.len());
    let mut failure = error("confirmation_required", count);
    failure.details = report;
    failure.hint = Some("Repeat with --with-lanes to close them too.".into());
    Err(failure)
}

struct Local {
    lanes: Vec<String>,
    left: Vec<String>,
    reaped: BTreeMap<String, Option<LaneNotes>>,
    kept: Vec<Value>,
}

type Cascade<'a> = std::pin::Pin<Box<dyn Future<Output = Result<Local, ErrorRecord>> + Send + 'a>>;

fn cascade<'a>(
    service: &'a Service,
    operation: &'a str,
    reap: Option<BTreeMap<String, LaneNotes>>,
    attempted: &'a mut BTreeSet<String>,
) -> Cascade<'a> {
    Box::pin(async move {
        for _ in 0..PASSES {
            let request = Request::Cascade {
                operation: operation.into(),
                reap: reap.clone(),
            };
            let Reply::Cascade {
                blocked,
                pending,
                lanes,
                left,
                reaped,
                kept,
            } = units::request(&service.writer, request)
                .await
                .map_err(unit_error)?
            else {
                return Err(error("internal", "unexpected lane cascade reply"));
            };
            if !blocked && pending.is_empty() {
                return Ok(Local {
                    lanes,
                    left,
                    reaped,
                    kept: kept.into_iter().map(|(name,reason)| json!({"unit":format!("{}:{name}",service.host),"reason":reason})).collect(),
                });
            }
            let mut failed = None;
            for child in pending {
                if let Err(failure) = jobs::attempt(service, &child, attempted).await
                    && (failed.is_none() || failure.code == "store_busy")
                {
                    failed = Some(failure);
                }
            }
            if let Some(failure) = failed {
                return Err(failure);
            }
            if blocked {
                break;
            }
        }
        Err(error("busy", "waiting for this unit's lanes to stop"))
    })
}

fn owes_pass(saved: &Snapshot, job: &units::Job) -> bool {
    matches!(job.command.as_str(), "stop" | "close")
        && runnable(job, &saved.units)
        && saved
            .units
            .iter()
            .any(|unit| unit.id == job.unit && may_own_lanes(unit))
}

pub(in crate::service) async fn owed(service: &Service) -> Result<Vec<String>, ErrorRecord> {
    let Some(context) = service.units.as_ref() else {
        return Ok(Vec::new());
    };
    let saved = snapshot(service).await?;
    let mut owed: Vec<_> = saved
        .jobs
        .iter()
        .filter(|job| owes_pass(&saved, job))
        .map(|job| job.operation.clone())
        .collect();
    if !owed.is_empty() {
        context.lane_passes.update(|passes| {
            owed.retain(|operation| {
                passes
                    .get(operation)
                    .is_none_or(|pass| pass.outcome.is_none() && pass.turn.try_lock().is_ok())
            });
        })?;
    }
    Ok(owed)
}

pub(in crate::service) async fn remote_pass(
    service: &Service,
    operation: &str,
) -> Result<(), ErrorRecord> {
    let Some(context) = service.units.as_ref() else {
        return Ok(());
    };
    let saved = snapshot(service).await?;
    let find = |job: &&units::Job| job.operation == operation && owes_pass(&saved, job);
    let Some(job) = saved.jobs.iter().find(find) else {
        return Ok(());
    };
    let Some(owner) = saved.units.iter().find(|unit| unit.id == job.unit) else {
        return Ok(());
    };
    let turn = context.lane_passes.update(|passes| {
        passes.retain(|operation, _| {
            let mut jobs = saved.jobs.iter();
            jobs.any(|job| &job.operation == operation && owes_pass(&saved, job))
        });
        passes.entry(operation.into()).or_default().turn.clone()
    })?;
    let _turn = turn.lock().await;
    if context.lane_passes.outcome(operation)?.is_some() {
        return Ok(());
    }
    let (lanes, unreachable) = remote(service, owner).await?;
    let (mut stopped, mut left) = (Vec::new(), Vec::new());
    let mut hosts: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for (host, id, name) in lanes {
        if job.with_lanes {
            hosts.entry(host).or_default().push((id, name));
        } else {
            left.push(json!({"unit":format!("{host}:{name}"),"reason":RUNNING}));
        }
    }
    let deadline = tokio::time::Instant::now() + STOP_WAIT;
    let stops = hosts.into_iter().map(|(host, lanes)| async move {
        let mut outcomes = Vec::new();
        for (id, name) in lanes {
            let outcome = stop_remote(service, &host, &id, deadline).await;
            outcomes.push((format!("{host}:{name}"), outcome));
        }
        outcomes
    });
    for (unit, outcome) in join_all(stops).await.into_iter().flatten() {
        match outcome {
            Ok(()) => stopped.push(unit),
            Err(failure) => left.push(json!({"unit":unit,"reason":failure.message})),
        }
    }
    let outcome =
        json!({"stopped_lanes":stopped,"left_lanes":left,"unreachable_hosts":unreachable});
    context.lane_passes.update(|passes| {
        passes.entry(operation.into()).or_default().outcome = Some(outcome);
    })
}

async fn stop_remote(
    service: &Service,
    host: &str,
    lane: &str,
    deadline: tokio::time::Instant,
) -> Result<(), ErrorRecord> {
    let late = || error("timeout", "The stop was not confirmed in time.");
    if tokio::time::Instant::now() >= deadline {
        return Err(late());
    }
    let mut caller = super::super::session_cmds::service_caller(service)?;
    let mut stop = targeting(CommandId::Stop, lane);
    stop.arguments.insert("with_lanes".into(), json!(true));
    let request = super::super::config::remote(service, &mut caller, stop, host, None);
    tokio::time::timeout_at(deadline, request)
        .await
        .map_err(|_| late())??;
    Ok(())
}

pub(super) async fn stop(
    service: &Service,
    operation: &str,
    owner: &Unit,
    attempted: &mut BTreeSet<String>,
) -> Outcome {
    let mut result = json!({});
    if may_own_lanes(owner) {
        let context = service
            .units
            .as_ref()
            .ok_or_else(|| error("internal", "unit context unavailable"))?;
        result = context
            .lane_passes
            .outcome(operation)?
            .ok_or_else(|| error("busy", "waiting for this unit's lanes on other hosts"))?;
    }
    let local = cascade(service, operation, None, attempted).await?;
    let qualified = |name: String| format!("{}:{name}", service.host);
    let stopped = local.lanes.into_iter().map(|name| json!(qualified(name)));
    let left = local
        .left
        .into_iter()
        .map(|name| json!({"unit":qualified(name),"reason":RUNNING}));
    let local: [(&str, Vec<Value>); 3] = [
        ("kept_lanes", local.kept),
        ("stopped_lanes", stopped.collect()),
        ("left_lanes", left.collect()),
    ];
    for (key, rows) in local {
        let mut all = rows;
        all.extend(result[key].as_array().into_iter().flatten().cloned());
        result[key] = json!(all);
    }
    Ok(result)
}

pub(super) async fn reap(
    service: &Service,
    job: &units::Job,
    owner: &str,
    result: &mut Value,
    attempted: &mut BTreeSet<String>,
) -> Result<(), ErrorRecord> {
    let saved = snapshot(service).await?;
    let askers = super::settle::askers(service).await?;
    let mut finished = BTreeMap::new();
    let mut interrupted = Vec::new();
    let row = |lane: &Unit, reason: &str| json!({"unit":format!("{}:{}",lane.host,lane.name),"reason":reason});
    for lane in lineage::lanes(&saved.units, owner) {
        if lane.phase != "stopped" {
            continue;
        }
        if !job.with_lanes && !super::settle::finished(service, &saved, lane).await? {
            interrupted.push(row(lane, units::lane::INTERRUPTED));
            continue;
        }
        let asking = super::settle::question(service, lane, &askers)
            .await?
            .map(|held| held.message);
        finished.insert(lane.id.clone(), LaneNotes { asking });
    }
    let mut local = cascade(service, &job.operation, Some(finished), attempted).await?;
    let mut asking = Vec::new();
    let reaped = select(
        service,
        Selection::Ids(local.reaped.keys().cloned().collect()),
    )
    .await?;
    for lane in &reaped {
        let question = match local.reaped.remove(&lane.id) {
            None => continue,
            Some(Some(notes)) => notes.asking,
            Some(None) => super::settle::question(service, lane, &askers)
                .await?
                .map(|held| held.message),
        };
        if let Some(question) = question {
            asking.push(row(lane, &question));
        }
    }
    result["reaped_lanes"] = json!(local.lanes);
    result["kept_lanes"] = json!(local.kept);
    result["interrupted_lanes"] = json!(interrupted);
    result["asking_lanes"] = json!(asking);
    Ok(())
}

pub(in crate::service) async fn unsaved(
    service: &Service,
    lane: &Unit,
    record: bool,
) -> Result<Option<String>, ErrorRecord> {
    let (home, saved) = (service.home.clone(), lane.clone());
    let kept = tokio::task::spawn_blocking(move || {
        units::worktree::unsaved(&home, &saved)
            .unwrap_or_else(|failure| Some(format!("Workspace was kept: {failure}")))
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))?;
    if record
        && lane.phase == "stopped"
        && let Some(reason) = &kept
        && lane.diagnostic != kept
    {
        let note = Request::Transition {
            unit: lane.id.clone(),
            operation: lane.operation_id.clone(),
            phase: "stopped".into(),
            diagnostic: Some(reason.clone()),
        };
        let _ = units::request(&service.writer, note).await;
    }
    Ok(kept)
}
