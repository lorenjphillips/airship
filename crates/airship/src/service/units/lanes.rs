use super::*;
use units::{Unit, lineage};

const HOST_WAIT: Duration = Duration::from_secs(3);
const PASSES: usize = 8;

type Remote = (Vec<(String, String, String)>, Vec<String>);
type Outcome = Result<Value, ErrorRecord>;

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
    if owner.spec.role == "lane" || owner.spec.runner.is_some() {
        return Ok((lanes, unreachable));
    }
    let parent = format!("{}:{}", service.host, owner.id);
    let hosts = Config::load(&service.home)?.hosts;
    for host in hosts.into_iter().filter(|host| host != &service.host) {
        let mut caller = super::super::session_cmds::service_caller(service)?;
        let mut list = targeting(CommandId::Ls, "");
        list.arguments.clear();
        let request = super::super::config::remote(service, &mut caller, list, &host, None);
        let Ok(Ok(data)) = tokio::time::timeout(HOST_WAIT, request).await else {
            unreachable.push(host);
            continue;
        };
        for lane in data["units"].as_array().into_iter().flatten() {
            if lane["owner"] == parent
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
    let (remote, unreachable) = remote(service, owner).await?;
    for (host, _, name) in remote {
        lanes.push(format!("{host}:{name}"));
    }
    let report = json!({"running_lanes":lanes.len(),"lanes":lanes,"unreachable_hosts":unreachable});
    if lanes.is_empty() || dry_run {
        return Ok(report);
    }
    let count = format!("This also stops running lanes: {}", lanes.len());
    let mut failure = error("confirmation_required", count);
    failure.details = report;
    failure.hint = Some("Repeat with --with-lanes to stop them too.".into());
    Err(failure)
}

type Cascade<'a> =
    std::pin::Pin<Box<dyn Future<Output = Result<Vec<String>, ErrorRecord>> + Send + 'a>>;

fn cascade<'a>(service: &'a Service, operation: &'a str, reap: Vec<String>) -> Cascade<'a> {
    Box::pin(async move {
        for _ in 0..PASSES {
            let request = Request::Cascade {
                operation: operation.into(),
                reap: reap.clone(),
            };
            let Reply::Cascade { pending, lanes } = units::request(&service.writer, request)
                .await
                .map_err(unit_error)?
            else {
                return Err(error("internal", "unexpected lane cascade reply"));
            };
            if pending.is_empty() {
                return Ok(lanes);
            }
            for child in pending {
                let _ = execute_job(service, &child).await;
            }
        }
        Err(error("busy", "waiting for this unit's lanes to stop"))
    })
}

pub(super) async fn stop(service: &Service, operation: &str, owner: &Unit) -> Outcome {
    let mut lanes: Vec<_> = cascade(service, operation, Vec::new())
        .await?
        .iter()
        .map(|name| format!("{}:{name}", service.host))
        .collect();
    let (remote, unreachable) = remote(service, owner).await?;
    for (host, id, name) in remote {
        let mut caller = super::super::session_cmds::service_caller(service)?;
        let mut stop = targeting(CommandId::Stop, &id);
        stop.arguments.insert("with_lanes".into(), json!(true));
        super::super::config::remote(service, &mut caller, stop, &host, None).await?;
        lanes.push(format!("{host}:{name}"));
    }
    Ok(json!({"stopped_lanes":lanes,"unreachable_hosts":unreachable}))
}

pub(super) async fn reap(
    service: &Service,
    operation: &str,
    owner: &str,
    result: &mut Value,
) -> Result<(), ErrorRecord> {
    let units = &snapshot(service).await?.units;
    let (mut clean, mut kept) = (Vec::new(), Vec::new());
    for lane in lineage::lanes(units, owner) {
        if lane.phase != "stopped" {
            continue;
        }
        if let Some(reason) = unsaved(service, lane, true).await? {
            kept.push(json!({"unit":format!("{}:{}",lane.host,lane.name),"reason":reason}));
        } else {
            clean.push(lane.id.clone());
        }
    }
    let mut reaped = Vec::new();
    if !clean.is_empty() {
        reaped = cascade(service, operation, clean).await.unwrap_or_default();
    }
    result["reaped_lanes"] = json!(reaped);
    result["kept_lanes"] = json!(kept);
    Ok(())
}

pub(in crate::service) async fn unsaved(
    service: &Service,
    lane: &Unit,
    record: bool,
) -> Result<Option<String>, ErrorRecord> {
    let spec = lane.spec.clone();
    let kept = tokio::task::spawn_blocking(move || {
        units::worktree::unsaved(&spec)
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
