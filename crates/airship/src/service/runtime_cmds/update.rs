use super::*;
use std::collections::BTreeSet;

static UPDATING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static BLOCKED: std::sync::LazyLock<tokio::sync::watch::Sender<BTreeSet<String>>> =
    std::sync::LazyLock::new(Default::default);

struct Block(String);
impl Block {
    fn new(runtime: &str) -> Self {
        BLOCKED.send_modify(|blocked| {
            blocked.insert(runtime.into());
        });
        Self(runtime.into())
    }
}
impl Drop for Block {
    fn drop(&mut self) {
        BLOCKED.send_modify(|blocked| {
            blocked.remove(&self.0);
        });
    }
}

pub(in crate::service) fn launchable(
    spec: &airship_engine::units::Spec,
) -> Result<(), ErrorRecord> {
    if BLOCKED.borrow().contains(&spec.runtime) && !airship_engine::units::plain::is_plain(spec) {
        return Err(error(
            "busy",
            format!(
                "{} is being updated on this host; retry when the update finishes",
                spec.runtime
            ),
        ));
    }
    Ok(())
}

pub(in crate::service) async fn released(
    service: &Service,
    runtime: &str,
) -> Result<(), ErrorRecord> {
    let mut blocked = BLOCKED.subscribe();
    let mut shutdown = service.stop.subscribe();
    tokio::select! {
        _ = blocked.wait_for(|blocked| !blocked.contains(runtime)) => Ok(()),
        _ = shutdown.changed() => Err(error("service_unavailable", "service stopped")),
    }
}

async fn users(service: &Service, runtime: &str) -> Result<Vec<String>, ErrorRecord> {
    use airship_engine::units::{plain::is_plain, steps};
    let snapshot = units::snapshot(service).await?;
    let mut users = Vec::new();
    for unit in snapshot.units.iter().filter(|unit| unit.closed.is_none()) {
        let starting = snapshot.jobs.iter().any(|job| {
            job.unit == unit.id
                && matches!(job.command.as_str(), "start" | "restart")
                && !matches!(job.phase.as_str(), "finished" | "cancelled")
        });
        if unit.phase == "stopped" && !starting {
            continue;
        }
        let direct = unit.spec.runtime == runtime && !is_plain(&unit.spec);
        if direct
            || unit.spec.runner.is_some()
                && steps::request(
                    &service.writer,
                    steps::Request::Current {
                        unit: unit.id.clone(),
                    },
                )
                .await
                .map_err(storage_error)?
                .is_some_and(|step| step.runtime == runtime)
        {
            users.push(unit.name.clone());
        }
    }
    Ok(users)
}

fn reason(output: &airship_engine::host::probe::Output) -> String {
    let bytes = if output.stderr.is_empty() {
        &output.stdout
    } else {
        &output.stderr
    };
    let text = String::from_utf8_lossy(bytes);
    text.lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("the runtime updater failed")
        .chars()
        .filter(|ch| !ch.is_control())
        .take(300)
        .collect()
}

fn state(previous: &Value, version: &Value, failed: bool) -> &'static str {
    match (previous.as_str(), version.as_str()) {
        _ if failed => "failed",
        (Some(previous), Some(version)) if previous == version => "current",
        (Some(_), Some(_)) => "updated",
        _ => "unknown",
    }
}

async fn update_runtime(
    service: &Service,
    runtime: &str,
    adapter: ReadAdapter,
    argv: Vec<String>,
    dry_run: bool,
) -> Result<Value, ErrorRecord> {
    let before = runtime_tools(service, runtime, adapter, true).await?;
    let previous = before["version"].clone();
    let mut row = json!({"host":service.host,"runtime":runtime,"previous":previous,
        "version":previous,"state":"not_installed","units":[],"error":null,"warning":null});
    if before["installed"] != true {
        return Ok(row);
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "runtime context is unavailable"))?;
    let gate = context.gate.lock().await;
    let block = (!dry_run).then(|| Block::new(runtime));
    let users = users(service, runtime).await?;
    drop(gate);
    if !users.is_empty() {
        row["state"] = json!("in_use");
        row["units"] = json!(users);
        return Ok(row);
    }
    if dry_run {
        row["state"] = json!("would_update");
        return Ok(row);
    }
    let failure = match probe_argv(service, argv, adapter, "update", None).await {
        Ok(output) if output.exit == Some(0) => None,
        Ok(output) => Some(reason(&output)),
        Err(_) => Some("the updater did not finish; its outcome is unknown".into()),
    };
    let after = runtime_tools(service, runtime, adapter, true).await;
    drop(block);
    row["version"] = after
        .as_ref()
        .map_or(Value::Null, |tools| tools["version"].clone());
    row["state"] = json!(state(&row["previous"], &row["version"], failure.is_some()));
    row["error"] = json!(failure);
    let refreshed = match after {
        Ok(tools) => super::probes::load_roster(service, runtime, adapter, tools)
            .await
            .map(|_| ()),
        Err(failure) => Err(failure),
    };
    if let Err(failure) = refreshed {
        row["warning"] = json!(format!("model list not refreshed: {}", failure.message));
    }
    Ok(row)
}

pub async fn update(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
) -> DispatchResult {
    external(caller)?;
    if caller.restrictions().read_only {
        return Err(error(
            "operator_only",
            "read-only callers cannot update runtimes",
        ));
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "runtime context is unavailable"))?;
    let requested = text(invocation, "runtime");
    let test = std::env::var("AIRSHIP_TEST").as_deref() == Ok("1");
    let targets: Vec<_> = context
        .read_adapters
        .iter()
        .filter(|(name, _)| roster::visible(name, test))
        .filter(|(name, _)| requested.is_empty() || requested == name.as_str())
        .filter_map(|(name, adapter)| {
            let argv = context.runtimes.get(name)?.probe_argv("update");
            (!argv.is_empty()).then_some((name, *adapter, argv))
        })
        .collect();
    if targets.is_empty() {
        return Err(error("runtime_not_installed", "runtime is unavailable"));
    }
    let _updating = UPDATING.try_lock().map_err(|_| {
        error(
            "busy",
            "a runtime update is already in progress on this host",
        )
    })?;
    let dry_run = invocation.options.get("dry_run") == Some(&Value::Bool(true));
    let results = gather(
        targets
            .iter()
            .map(|(name, adapter, argv)| {
                update_runtime(service, name, *adapter, argv.clone(), dry_run)
            })
            .collect(),
    )
    .await;
    let rows: Vec<Value> = results
        .into_iter()
        .zip(&targets)
        .map(|(result, (name, _, _))| {
            result.unwrap_or_else(|failure| {
                json!({"host":service.host,"runtime":name,"previous":null,"version":null,
                    "state":"failed","units":[],"error":failure.message,"warning":null})
            })
        })
        .collect();
    let failed: Vec<_> = rows
        .iter()
        .filter(|row| row["state"] == "failed" || !dry_run && row["state"] == "in_use")
        .filter_map(|row| row["runtime"].as_str())
        .collect();
    if failed.is_empty() {
        return Ok((json!({"updates":rows}), None));
    }
    let mut failure = error(
        "partial",
        format!("runtimes not updated: {}", failed.join(", ")),
    );
    failure.details = json!({"report":{"updates":rows}});
    Err(failure)
}
