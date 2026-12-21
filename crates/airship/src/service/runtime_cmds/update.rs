use super::*;

static UPDATING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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
        "version":previous,"state":"not_installed","error":null});
    if before["installed"] != true {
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
    let after = super::probes::runtime_roster(service, runtime, adapter, true).await;
    row["version"] = after.map_or(Value::Null, |(tools, _)| tools["version"].clone());
    row["state"] = json!(state(&row["previous"], &row["version"], failure.is_some()));
    row["error"] = json!(failure);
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
                    "state":"failed","error":failure.message})
            })
        })
        .collect();
    let failed: Vec<_> = rows
        .iter()
        .filter(|row| row["state"] == "failed")
        .filter_map(|row| row["runtime"].as_str())
        .collect();
    if failed.is_empty() {
        return Ok((json!({"updates":rows}), None));
    }
    let mut failure = error(
        "partial",
        format!("runtime updates failed: {}", failed.join(", ")),
    );
    failure.details = json!({"report":{"updates":rows}});
    Err(failure)
}
