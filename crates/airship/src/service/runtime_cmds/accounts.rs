use super::*;
use airship_engine::{
    runtimes::accounts::{self as engine_accounts, Account, Identity, Registry},
    units::{self as engine_units, plain},
};

fn failure(failure: airship_engine::runtimes::AdapterError) -> ErrorRecord {
    error(&failure.code, failure.message)
}

fn adapters(service: &Service) -> Result<BTreeMap<String, ReadAdapter>, ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "runtime context is unavailable"))?;
    let test = std::env::var("AIRSHIP_TEST").as_deref() == Ok("1");
    Ok(context
        .read_adapters
        .iter()
        .filter(|(name, _)| roster::visible(name, test))
        .map(|(name, adapter)| (name.clone(), *adapter))
        .collect())
}

fn registry(
    service: &Service,
    adapters: &BTreeMap<String, ReadAdapter>,
) -> Result<Registry, ErrorRecord> {
    Ok(Registry::load(&service.home)
        .map_err(failure)?
        .with_runtimes(adapters.keys().map(String::as_str)))
}

fn inherited() -> BTreeMap<String, String> {
    ["HOME", "CODEX_HOME", "CLAUDE_CONFIG_DIR", "GEMINI_HOME"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok().map(|value| (key.to_owned(), value)))
        .collect()
}

fn account_home(account: &Account, adapter: ReadAdapter) -> PathBuf {
    account
        .home
        .clone()
        .unwrap_or_else(|| adapter.config_home(&inherited()))
}

pub(in crate::service) fn apply_selection(
    home: &Path,
    runtime: &str,
    adapter: Option<ReadAdapter>,
    selector: Option<&str>,
    env: &mut BTreeMap<String, String>,
) -> Result<Account, ErrorRecord> {
    let registry = Registry::load(home)
        .map_err(failure)?
        .with_runtimes([runtime]);
    let account = registry.select(runtime, selector).map_err(failure)?.clone();
    engine_accounts::apply(
        &account,
        adapter,
        adapter.and_then(|adapter| std::env::var(adapter.home_variable()).ok()),
        env,
    );
    Ok(account)
}

pub(super) async fn probed(
    service: &Service,
    adapter: ReadAdapter,
    account: &Account,
    refresh: bool,
    fan_out: bool,
) -> Result<Identity, ErrorRecord> {
    let runtime = &account.runtime;
    let key = format!("account:{}", account.id);
    if !refresh
        && let Some(saved) = probes::current_login(service, &key, 60).await?
        && let Ok(identity) = serde_json::from_value::<Identity>(saved)
    {
        return Ok(identity);
    }
    let argv = service
        .units
        .as_ref()
        .and_then(|context| context.runtimes.get(runtime))
        .ok_or_else(|| error("runtime_not_installed", "runtime adapter is unavailable"))?
        .probe_argv("status");
    let (launcher, executable) = probe_context(service)?;
    let spec = adapter.account_probe(
        probe_spec(argv, adapter, "status", &service.home),
        account,
        false,
    );
    let identity = tokio::select! {
        output = run_probe(launcher, &executable, adapter, "status", spec) => output
            .map(|output| adapter.probed_identity(output.exit, &output.stdout, &output.stderr))
            .unwrap_or_default(),
        _ = tokio::time::sleep(Duration::from_secs(6)), if fan_out => Identity::default(),
    };
    runtime_cache(
        service,
        roster::CacheRequest::Put {
            key,
            version: String::new(),
            data: serde_json::to_value(&identity)
                .map_err(|_| error("internal", "identity serialization failed"))?,
        },
    )
    .await?;
    if account.home.is_none() {
        probes::record_login(service, runtime, adapter, identity.signed_in).await?;
    }
    Ok(identity)
}

async fn identity(
    service: &Service,
    adapter: ReadAdapter,
    account: &Account,
    refresh: bool,
    fan_out: bool,
) -> Identity {
    let directory = account_home(account, adapter);
    let stored = tokio::task::spawn_blocking(move || adapter.stored_identity(&directory))
        .await
        .ok()
        .flatten();
    match stored {
        Some(identity) if account.home.is_some() => identity,
        Some(identity) if identity.signed_in == Some(true) => {
            let _ = probes::record_stored_login(service, account, adapter).await;
            identity
        }
        _ => probed(service, adapter, account, refresh, fan_out)
            .await
            .unwrap_or_default(),
    }
}

pub(in crate::service) async fn account_sign_in(
    service: &Service,
    adapter: ReadAdapter,
    account: &Account,
    refresh: bool,
) -> Option<bool> {
    identity(service, adapter, account, refresh, false)
        .await
        .signed_in
}

pub(in crate::service) async fn launch_accounts(
    service: &Service,
    runtime: &str,
    adapter: ReadAdapter,
) -> Result<Vec<(Account, bool, Option<bool>)>, ErrorRecord> {
    let registry = Registry::load(&service.home)
        .map_err(failure)?
        .with_runtimes([runtime]);
    let mut listed = Vec::new();
    for account in registry
        .accounts
        .iter()
        .filter(|account| account.runtime == runtime)
    {
        let stored = match account.home.clone() {
            Some(directory) => {
                tokio::task::spawn_blocking(move || adapter.stored_identity(&directory))
                    .await
                    .ok()
                    .flatten()
                    .and_then(|identity| identity.signed_in)
            }
            None => None,
        };
        let signed_in = match stored {
            Some(signed_in) => Some(signed_in),
            None => probes::shown_login(service, &format!("account:{}", account.id))
                .await?
                .and_then(|saved| serde_json::from_value::<Identity>(saved).ok())
                .and_then(|identity| identity.signed_in),
        };
        listed.push((account.clone(), registry.is_default(account), signed_in));
    }
    Ok(listed)
}

fn live_usage(
    projection: Result<airship_engine::observations::Projection, ErrorRecord>,
) -> Result<Option<Value>, ErrorRecord> {
    match projection {
        Ok(mut projection) => Ok(Some(projection.data["usage"].take())),
        Err(failure) if failure.code == "store_busy" => Ok(None),
        Err(failure) => Err(failure),
    }
}

fn merge_retained(
    observed: &mut BTreeMap<String, Vec<Value>>,
    retained: storage::Result<Value>,
) -> bool {
    let Ok(Value::Object(retained)) = retained else {
        return false;
    };
    for (account, rows) in retained {
        if let Value::Array(rows) = rows {
            observed.entry(account).or_default().extend(rows);
        }
    }
    true
}

async fn rows(
    service: &Service,
    refresh: bool,
    fan_out: bool,
) -> Result<(Vec<Value>, bool), ErrorRecord> {
    let adapters = adapters(service)?;
    let registry = registry(service, &adapters)?;
    let mut observed: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut complete = true;
    for unit in units::snapshot(service).await?.units.iter().filter(|unit| {
        unit.closed.is_none()
            && !plain::is_plain(&unit.spec)
            && adapters.contains_key(&unit.spec.runtime)
    }) {
        let projection = super::super::observations::projection(service, unit).await;
        let Some(usage) = live_usage(projection)? else {
            complete = false;
            continue;
        };
        if usage.is_object() {
            observed
                .entry(engine_accounts::of(
                    &unit.spec.runtime,
                    &unit.spec.launch.env,
                ))
                .or_default()
                .push(usage);
        }
    }
    complete &= merge_retained(
        &mut observed,
        airship_engine::sessions::request(
            &service.writer,
            airship_engine::sessions::Request::AccountUsage,
        )
        .await,
    );
    let now = now() as f64;
    let identities = gather(
        registry
            .accounts
            .iter()
            .filter_map(|account| {
                adapters
                    .get(&account.runtime)
                    .map(|adapter| identity(service, *adapter, account, refresh, fan_out))
            })
            .collect(),
    )
    .await;
    let mut result = Vec::new();
    for (account, identity) in registry
        .accounts
        .iter()
        .filter(|account| adapters.contains_key(&account.runtime))
        .zip(identities)
    {
        let Some(adapter) = adapters.get(&account.runtime).copied() else {
            continue;
        };
        let directory = account_home(account, adapter);
        let recent = tokio::task::spawn_blocking(move || adapter.recent_usage(&directory))
            .await
            .ok()
            .flatten();
        let usage = recent.unwrap_or_else(|| {
            let mut windows: Vec<Value> = Vec::new();
            let mut plan = Value::Null;
            let mut limit = None::<f64>;
            for row in observed.get(&account.id).into_iter().flatten() {
                if plan.is_null() {
                    plan = row["plan"].clone();
                }
                if let Some(until) = row["limit_until"].as_f64() {
                    limit = Some(limit.map_or(until, |old| old.max(until)));
                }
                for window in row["windows"].as_array().into_iter().flatten() {
                    match windows.iter_mut().find(|old| old["id"] == window["id"]) {
                        Some(old)
                            if old["observed_at"].as_f64().unwrap_or(0.0)
                                <= window["observed_at"].as_f64().unwrap_or(0.0) =>
                        {
                            *old = window.clone();
                        }
                        Some(_) => {}
                        None => windows.push(window.clone()),
                    }
                }
            }
            json!({"plan":plan,"windows":windows,"limit_until":limit})
        });
        result.push(json!({
            "id": account.id,
            "runtime": account.runtime,
            "name": account.name,
            "home": if fan_out { None } else { account.home.as_ref() },
            "default": registry.is_default(account),
            "signed_in": identity.signed_in,
            "email": identity.email,
            "plan": identity.plan.map(Value::String).unwrap_or_else(|| usage["plan"].clone()),
            "windows": engine_accounts::windows(&usage, now),
            "exhausted_until": engine_accounts::exhausted_until(&usage, now).map(|until| until as i64),
        }));
    }
    Ok((result, complete))
}

async fn users(service: &Service, account: &Account) -> Result<Vec<String>, ErrorRecord> {
    Ok(units::snapshot(service)
        .await?
        .units
        .iter()
        .filter(|unit| {
            unit.closed.is_none()
                && unit.spec.runtime == account.runtime
                && !plain::is_plain(&unit.spec)
                && engine_accounts::of(&unit.spec.runtime, &unit.spec.launch.env) == account.id
        })
        .map(|unit| unit.name.clone())
        .collect())
}

pub(super) async fn finish(service: &Service, receipt: Option<Receipt>) -> Result<(), ErrorRecord> {
    let Some(operation) = receipt.and_then(|receipt| receipt.job) else {
        return Ok(());
    };
    if units::snapshot(service)
        .await?
        .jobs
        .iter()
        .any(|job| job.operation == operation && job.phase == "accepted")
    {
        engine_units::request(
            &service.writer,
            engine_units::Request::JobPhase {
                operation: operation.clone(),
                from: "accepted".into(),
                phase: "ready".into(),
            },
        )
        .await
        .map_err(storage_error)?;
    }
    units::run_job(service, &operation).await?;
    Ok(())
}

async fn sign_in(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: airship_protocol::ipc::RequestKey,
    adapter: ReadAdapter,
    account: &Account,
) -> DispatchResult {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "runtime context is unavailable"))?;
    super::sign_out::available(context, &account.id)?;
    let name = format!("signin-{}-{}", account.runtime, account.name);
    let target = format!("{}:{name}", service.host);
    let reply = json!({"unit":name,"target":target,"account":account.id});
    let existing = units::snapshot(service)
        .await?
        .units
        .iter()
        .find(|unit| unit.name == name && unit.closed.is_none())
        .cloned();
    if let Some(unit) = &existing
        && unit.phase == "live"
        && plain::result(&context.launcher.paths, unit)
            .map_err(storage_error)?
            .is_none()
    {
        return Ok((reply, None));
    }
    let child = |label: &str| airship_protocol::ipc::RequestKey {
        random: engine_units::session_ops::child_key(&key.random, label),
        issued_at: key.issued_at,
    };
    if existing.is_some() {
        let close = Invocation {
            command: CommandId::Close,
            arguments: json!({"target":target})
                .as_object()
                .cloned()
                .unwrap_or_default(),
            options: invocation.options.clone(),
        };
        let (_, receipt) = units::dispatch(service, caller, &close, Some(child("close"))).await?;
        finish(service, receipt).await?;
    }
    let program = context
        .runtimes
        .get(&account.runtime)
        .and_then(|runtime| runtime.probe_argv("status").into_iter().next())
        .ok_or_else(|| error("runtime_not_installed", "runtime adapter is unavailable"))?;
    let path = airship_engine::config::command_path(
        &service.home,
        &std::env::var_os("PATH").unwrap_or_default(),
    )?;
    let program = plain::resolve_command(&[program], &service.home, &path)
        .map_err(|_| error("runtime_not_installed", "runtime executable was not found"))?
        .remove(0);
    let mut argv = vec!["--".to_owned(), "/usr/bin/env".to_owned()];
    if let Some(home) = &account.home {
        argv.push(format!("{}={}", adapter.home_variable(), home.display()));
    }
    argv.extend(
        adapter
            .login_environment()
            .into_iter()
            .map(|(key, value)| format!("{key}={value}")),
    );
    argv.push(program);
    argv.extend(adapter.login_home_arguments(&account_home(account, adapter)));
    argv.extend(adapter.login_arguments(account.home.is_some()));
    let directory = account.home.clone().unwrap_or_else(|| service.home.clone());
    let run = Invocation {
        command: CommandId::LaneRun,
        arguments: json!({"name":name,"cwd":directory,"argv":argv,"tag":[format!("account={}",account.id),"kind=sign-in"]})
            .as_object()
            .cloned()
            .unwrap_or_default(),
        options: invocation.options.clone(),
    };
    let (_, receipt) = units::dispatch(service, caller, &run, Some(child("start"))).await?;
    finish(service, receipt).await?;
    runtime_cache(
        service,
        roster::CacheRequest::Put {
            key: format!("account:{}", account.id),
            version: String::new(),
            data: Value::Null,
        },
    )
    .await?;
    Ok((reply, None))
}

pub(in crate::service) fn account_host(
    command: CommandId,
    host: &str,
    envelope: &mut Envelope,
    reachable: bool,
) {
    let mut row = match command {
        CommandId::AccountsSignOut => envelope.data["hosts"][0].clone(),
        _ if envelope.error.is_none() => envelope.data.take(),
        _ => Value::Null,
    };
    if !row.is_object() {
        row = json!({});
        envelope
            .error
            .get_or_insert_with(|| error("delegation_invalid", "host omitted its account result"));
    }
    row["host"] = json!(host);
    if let Some(failure) = &envelope.error {
        row["reachable"] = json!(reachable);
        row["error"] = json!(failure);
    }
    envelope.data = json!({"hosts":[row]});
}

pub async fn accounts(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    if invocation.command == CommandId::AccountsSignOut {
        return super::sign_out::sign_out(service, caller, invocation, key).await;
    }
    let fan_out = invocation.options.contains_key("fan_out");
    if invocation.command == CommandId::AccountsLs {
        let (accounts, complete) = rows(service, flag(invocation, "refresh"), fan_out).await?;
        return Ok((json!({"accounts":accounts,"complete":complete}), None));
    }
    caller
        .require_verified()
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
    if caller.restrictions().read_only {
        return Err(error(
            "operator_only",
            "read-only callers cannot change accounts",
        ));
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "runtime context is unavailable"))?;
    let adapters = adapters(service)?;
    if invocation.command == CommandId::AccountsSignIn {
        let registry = registry(service, &adapters)?;
        let account = registry
            .get(text(invocation, "id"))
            .map_err(failure)?
            .clone();
        let adapter = *adapters
            .get(&account.runtime)
            .ok_or_else(|| error("runtime_not_installed", "runtime adapter is unavailable"))?;
        let key = key.ok_or_else(|| error("bad_args", "mutation requires request key"))?;
        return sign_in(service, caller, invocation, key, adapter, &account).await;
    }
    let guard = context.gate.lock().await;
    let mut registry = registry(service, &adapters)?;
    let account = match invocation.command {
        CommandId::AccountsAdd => {
            let runtime = text(invocation, "runtime");
            let adapter = *adapters
                .get(runtime)
                .ok_or_else(|| error("runtime_not_installed", "runtime adapter is unavailable"))?;
            let name = text(invocation, "name");
            if fan_out
                && engine_accounts::valid_name(name)
                && name != "default"
                && let Ok(existing) = registry.get(&engine_accounts::id(runtime, name))
                && existing.runtime == runtime
                && existing.name == name
            {
                return Ok((json!({"account":existing.id}), None));
            }
            let shared = adapter.config_home(&inherited());
            registry
                .add(&service.home, adapter, runtime, name, &shared)
                .map_err(failure)?
        }
        CommandId::AccountsDefault => registry
            .set_default(text(invocation, "id"))
            .map_err(failure)?,
        CommandId::AccountsRm => {
            let account = registry
                .get(text(invocation, "id"))
                .map_err(failure)?
                .clone();
            super::sign_out::available(context, &account.id)?;
            let users = users(service, &account).await?;
            if !users.is_empty() {
                return Err(error(
                    "busy",
                    format!(
                        "account {} is still used by {}; close those units or move them with `airship restart <unit> --account <other>` first",
                        account.id,
                        users.join(", ")
                    ),
                ));
            }
            registry
                .remove(&service.home, &account.id)
                .map_err(failure)?
        }
        _ => return Err(error("bad_args", "unknown account command")),
    };
    registry.save(&service.home).map_err(failure)?;
    drop(guard);
    if fan_out {
        return Ok((json!({"account":account.id}), None));
    }
    let (rows, complete) = rows(service, false, false).await?;
    Ok((
        json!({"account":rows.iter().find(|row| row["id"] == account.id),"accounts":rows,"complete":complete}),
        None,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_busy_store_marks_the_reading_incomplete_and_keeps_live_windows() {
        let live = json!({"windows":[{"id":"5h"}]});
        let mut observed = BTreeMap::from([("stub:default".to_owned(), vec![live.clone()])]);
        assert!(!merge_retained(
            &mut observed,
            Err(storage::Error::StoreBusy)
        ));
        assert_eq!(observed["stub:default"], [live]);
        assert!(merge_retained(&mut observed, Ok(json!({}))));
    }

    #[test]
    fn a_busy_projection_is_skipped_and_other_failures_still_surface() {
        assert_eq!(
            live_usage(Err(storage_error(storage::Error::StoreBusy))),
            Ok(None)
        );
        assert!(live_usage(Err(storage_error(storage::Error::Closed))).is_err());
    }
}
