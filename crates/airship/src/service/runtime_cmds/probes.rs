use super::*;
use airship_engine::runtimes::accounts::Account;

pub(super) async fn runtime_cache(
    service: &Service,
    request: roster::CacheRequest,
) -> Result<Option<Value>, ErrorRecord> {
    match service
        .writer
        .submit(DbRequest::RuntimeCache(request))
        .await
        .map_err(storage_error)?
    {
        DbReply::RuntimeCache(value) => Ok(value),
        _ => Err(error("internal", "unexpected runtime cache reply")),
    }
}
const SIGNED_OUT_FRESH: u64 = 10;
const SIGNED_OUT_SHOWN: u64 = 1200;

fn says_signed_out(saved: &Value) -> bool {
    saved["logged_in"] == false || saved["signed_in"] == false
}

async fn saved_login(
    service: &Service,
    key: &str,
    max_age: u64,
    signed_out_age: u64,
) -> Result<Option<Value>, ErrorRecord> {
    let get = |max_age| roster::CacheRequest::Get {
        key: key.to_owned(),
        version: None,
        max_age,
    };
    let Some(mut saved) = runtime_cache(service, get(max_age)).await? else {
        return Ok(None);
    };
    let login_at = saved
        .as_object_mut()
        .and_then(|saved| saved.remove("login_at"))
        .and_then(|at| at.as_u64());
    if !says_signed_out(&saved) {
        return Ok(Some(saved));
    }
    match login_at {
        Some(at) => Ok(now()
            .checked_sub(at)
            .is_some_and(|age| age <= signed_out_age)
            .then_some(saved)),
        None => runtime_cache(service, get(max_age.min(signed_out_age))).await,
    }
}

pub(super) async fn current_login(
    service: &Service,
    key: &str,
    max_age: u64,
) -> Result<Option<Value>, ErrorRecord> {
    saved_login(service, key, max_age, SIGNED_OUT_FRESH).await
}

pub(super) async fn shown_login(
    service: &Service,
    key: &str,
) -> Result<Option<Value>, ErrorRecord> {
    saved_login(service, key, u64::MAX, SIGNED_OUT_SHOWN).await
}

pub(super) async fn record_login(
    service: &Service,
    runtime: &str,
    adapter: ReadAdapter,
    signed_in: Option<bool>,
) -> Result<(), ErrorRecord> {
    let remedy = roster::tool_row(adapter, runtime, true, None, signed_in)["remedy"].take();
    runtime_cache(
        service,
        roster::CacheRequest::Login {
            key: format!("tools:{runtime}"),
            logged_in: signed_in,
            remedy,
        },
    )
    .await?;
    Ok(())
}

pub(super) async fn record_stored_login(
    service: &Service,
    account: &Account,
    adapter: ReadAdapter,
) -> Result<(), ErrorRecord> {
    record_login(service, &account.runtime, adapter, Some(true)).await?;
    let key = format!("account:{}", account.id);
    let probed = roster::CacheRequest::Get {
        key: key.clone(),
        version: None,
        max_age: u64::MAX,
    };
    if runtime_cache(service, probed)
        .await?
        .is_some_and(|saved| says_signed_out(&saved))
    {
        runtime_cache(
            service,
            roster::CacheRequest::Put {
                key,
                version: String::new(),
                data: Value::Null,
            },
        )
        .await?;
    }
    Ok(())
}

pub(super) fn probe_context(
    service: &Service,
) -> Result<(&airship_engine::units::Launcher, std::path::PathBuf), ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "runtime context is unavailable"))?;
    let executable = std::env::current_exe()
        .map_err(|_| error("internal", "native helper executable is unavailable"))?;
    Ok((&context.launcher, executable))
}
pub(in crate::service) async fn native_probe(
    service: &Service,
    adapter: ReadAdapter,
    kind: &str,
    cwd: Option<&Path>,
) -> Result<airship_engine::host::probe::Output, ErrorRecord> {
    probe_argv(
        service,
        roster::native_argv(adapter, kind),
        adapter,
        kind,
        cwd,
    )
    .await
}

pub(super) async fn native_environment(
    service: &Service,
) -> Result<BTreeMap<String, String>, ErrorRecord> {
    let (launcher, executable) = probe_context(service)?;
    let spec = airship_engine::host::probe::Spec {
        argv: Vec::new(),
        cwd: service.home.clone(),
        environment: BTreeMap::new(),
        timeout_ms: 5000,
        byte_limit: 65536,
        terminal: false,
        read_environment: [
            "HOME",
            "CODEX_HOME",
            "CLAUDE_CONFIG_DIR",
            "ANTHROPIC_MODEL",
            "GEMINI_HOME",
        ]
        .into_iter()
        .map(String::from)
        .collect(),
        ..Default::default()
    };
    let output = airship_engine::host::probe::run(
        launcher.server.clone(),
        &launcher.paths,
        &executable,
        spec,
    )
    .await
    .map_err(|_| error("not_ready", "managed runtime context is unavailable"))?;
    serde_json::from_slice(&output.stdout)
        .map_err(|_| error("not_ready", "managed runtime environment is unavailable"))
}
pub(super) async fn runtime_tools(
    service: &Service,
    runtime: &str,
    adapter: ReadAdapter,
    refresh: bool,
) -> Result<Value, ErrorRecord> {
    let key = format!("tools:{runtime}");
    if !refresh && let Some(value) = current_login(service, &key, 600).await? {
        return Ok(value);
    }
    let runtime_adapter = service
        .units
        .as_ref()
        .and_then(|context| context.runtimes.get(runtime))
        .ok_or_else(|| error("runtime_not_installed", "runtime adapter is unavailable"))?;
    let mut results = gather(
        ["version", "status", "help"]
            .into_iter()
            .map(|kind| {
                probe_argv(
                    service,
                    runtime_adapter.probe_argv(kind),
                    adapter,
                    kind,
                    None,
                )
            })
            .collect(),
    )
    .await
    .into_iter();
    let version = results
        .next()
        .ok_or_else(|| error("internal", "missing runtime version probe"))??;
    let installed = version.exit != Some(127);
    let native_version = if version.exit == Some(0) {
        roster::native_version(&version.stdout, &version.stderr)
    } else {
        None
    };
    let status = results.next().and_then(Result::ok).and_then(|output| {
        airship_engine::runtimes::signin::status(
            adapter,
            output.exit,
            &output.stdout,
            &output.stderr,
        )
    });
    let help = results
        .next()
        .and_then(Result::ok)
        .filter(|output| output.exit == Some(0))
        .map(|output| roster::help_metadata(&output.stdout))
        .unwrap_or_else(|| json!({}));
    let mut value = roster::tool_row(
        adapter,
        runtime,
        installed,
        native_version.as_deref(),
        status,
    );
    if help["auto"] != true {
        value["permission_modes"] = json!(["ask", "unattended"]);
    }
    value["discovery"] = help;
    runtime_cache(
        service,
        roster::CacheRequest::Put {
            key,
            version: native_version.unwrap_or_default(),
            data: value.clone(),
        },
    )
    .await?;
    Ok(value)
}
pub(super) async fn runtime_roster(
    service: &Service,
    runtime: &str,
    adapter: ReadAdapter,
    refresh: bool,
) -> Result<(Value, Roster), ErrorRecord> {
    let mut tools = runtime_tools(service, runtime, adapter, refresh).await?;
    let version = tools["version"].as_str().unwrap_or_default().to_owned();
    let key = format!("models:{runtime}");
    if !refresh
        && let Some(saved) = runtime_cache(
            service,
            roster::CacheRequest::Get {
                key: key.clone(),
                version: Some(version.clone()),
                max_age: 600,
            },
        )
        .await?
    {
        tools["roster_at"] = saved.get("_roster_at").cloned().unwrap_or(Value::Null);
        if let Ok(roster) = serde_json::from_value(saved) {
            return Ok((tools, roster));
        }
    }
    load_roster(service, runtime, adapter, tools).await
}
pub(super) async fn load_roster(
    service: &Service,
    runtime: &str,
    adapter: ReadAdapter,
    mut tools: Value,
) -> Result<(Value, Roster), ErrorRecord> {
    let version = tools["version"].as_str().unwrap_or_default().to_owned();
    let key = format!("models:{runtime}");
    if tools["installed"] == false {
        return Ok((tools, Roster::default()));
    }
    let environment = native_environment(service).await?;
    let argv = service
        .units
        .as_ref()
        .and_then(|context| context.runtimes.get(runtime))
        .map(|runtime| runtime.probe_argv("roster"))
        .unwrap_or_default();
    let native = if argv.is_empty() {
        None
    } else {
        probe_argv(service, argv, adapter, "roster", None)
            .await
            .ok()
            .filter(|output| output.exit == Some(0))
            .and_then(|output| roster::native_roster(adapter, &output.stdout))
    };
    let help = tools["discovery"].clone();
    let roster = tokio::task::spawn_blocking(move || {
        roster::load_native(adapter, &environment, &help, native.as_ref())
    })
    .await
    .map_err(|_| error("internal", "native metadata worker failed"))??;
    let fetched_at = now();
    tools["roster_at"] = json!(fetched_at);
    let mut saved = serde_json::to_value(&roster)
        .map_err(|_| error("internal", "roster serialization failed"))?;
    saved["_roster_at"] = json!(fetched_at);
    runtime_cache(
        service,
        roster::CacheRequest::Put {
            key,
            version,
            data: saved,
        },
    )
    .await?;
    Ok((tools, roster))
}
pub async fn runtime_reads(service: &Service, invocation: &Invocation) -> DispatchResult {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "runtime context is unavailable"))?;
    let requested = text(invocation, "runtime");
    let refresh = flag(invocation, "refresh");
    let adapters = context
        .read_adapters
        .iter()
        .filter(|(name, _)| requested.is_empty() || requested == name.as_str())
        .map(|(name, adapter)| (name.clone(), *adapter))
        .collect::<Vec<_>>();
    if invocation.command == CommandId::RuntimesLs {
        let results = gather(
            adapters
                .iter()
                .map(|(name, adapter)| runtime_tools(service, name, *adapter, false))
                .collect(),
        )
        .await;
        let runtimes = results.into_iter().collect::<Result<Vec<_>, _>>()?;
        return Ok((json!({"runtimes":runtimes}), None));
    }
    let document = document::Document::load(&service.home)?;
    let config = document.resolved(Some(&service.host), "", &service.home)?;
    let results = gather(
        adapters
            .iter()
            .map(|(name, adapter)| runtime_roster(service, name, *adapter, refresh))
            .collect(),
    )
    .await;
    let mut rows = json!({});
    for ((name, adapter), result) in adapters.into_iter().zip(results) {
        let (tools, mut roster) = result?;
        for id in config["models"][&name]["extra"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            roster.include_configured(id, config["models"][&name]["windows"][id].as_u64());
        }
        for role in ["default", "orchestrator", "lane", "agent"] {
            if config["models"][&name][role]["provider"].as_str().is_none()
                && let Some(id) = config["models"][&name][role]["model"].as_str()
            {
                roster.include_configured(id, config["models"][&name]["windows"][id].as_u64());
            }
        }
        include_provider_models(service, &config, adapter, &mut roster).await?;
        rows[&name] = json!({"installed":tools["installed"],"version":tools["version"],"min_version":tools["min_version"],"logged_in":tools["logged_in"],"roster_at":tools["roster_at"],"roster_source":"native","default_model":roster.default_model,"default_source":"runtime","models":roster.models.into_iter().filter(|model|flag(invocation,"all")||!model.hidden).collect::<Vec<_>>()});
    }
    Ok((json!({"hosts":[{"id":service.host,"runtimes":rows}]}), None))
}

pub(in crate::service) async fn cached_roster(
    service: &Service,
    runtime: &str,
) -> Result<Roster, ErrorRecord> {
    let tools = runtime_cache(
        service,
        roster::CacheRequest::Get {
            key: format!("tools:{runtime}"),
            version: None,
            max_age: 600,
        },
    )
    .await?;
    let version = tools
        .as_ref()
        .and_then(|tools| tools["version"].as_str())
        .map(String::from);
    let value = runtime_cache(
        service,
        roster::CacheRequest::Get {
            key: format!("models:{runtime}"),
            version,
            max_age: 600,
        },
    )
    .await?;
    Ok(value
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default())
}

pub(in crate::service) async fn refresh_rosters(service: &Service) {
    let Some(context) = service.units.as_ref() else {
        return;
    };
    for (name, adapter) in &context.read_adapters {
        let _ = runtime_roster(service, name, *adapter, true).await;
    }
}

pub(in crate::service) async fn saved_roster(
    service: &Service,
    runtime: &str,
) -> Result<(Value, Roster, Option<u64>), ErrorRecord> {
    let mut saved = Vec::new();
    for kind in ["tools", "models"] {
        saved.push(
            runtime_cache(
                service,
                roster::CacheRequest::Get {
                    key: format!("{kind}:{runtime}"),
                    version: None,
                    max_age: u64::MAX,
                },
            )
            .await?
            .unwrap_or(Value::Null),
        );
    }
    let models = saved.pop().unwrap_or(Value::Null);
    let mut tools = saved.pop().unwrap_or(Value::Null);
    if says_signed_out(&tools)
        && shown_login(service, &format!("tools:{runtime}"))
            .await?
            .is_none()
    {
        tools["logged_in"] = Value::Null;
    }
    let at = models["_roster_at"].as_u64();
    Ok((
        tools,
        serde_json::from_value(models).unwrap_or_default(),
        at,
    ))
}

pub(in crate::service) async fn include_provider_models(
    service: &Service,
    config: &Value,
    adapter: ReadAdapter,
    roster: &mut Roster,
) -> Result<(), ErrorRecord> {
    use airship_engine::runtimes::providers;
    if adapter.endpoint_spec().is_none() {
        return Ok(());
    }
    let configured = providers::configured(config)?;
    let compatible: Vec<_> = configured
        .values()
        .filter(|provider| providers::supports(adapter, &provider.wire_api))
        .collect();
    if compatible.is_empty() {
        return Ok(());
    }
    let request = providers::Request::CachedRoster(
        compatible
            .iter()
            .map(|provider| (provider.id.clone(), provider.base_url.clone()))
            .collect(),
    );
    let cached = match provider_request(service, request).await {
        Ok(providers::Reply::CachedRoster(cached)) => cached,
        _ => Default::default(),
    };
    for provider in compatible {
        let fetched = cached
            .get(&provider.id)
            .map(Vec::as_slice)
            .unwrap_or_default();
        roster.include_provider(adapter, provider, fetched);
    }
    Ok(())
}
