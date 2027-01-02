use super::*;
use airship_engine::{
    config::document,
    projects::{self, Limits, Project, Recent},
    runtimes::roster::{self, CacheRequest},
    units::{LocationQuery, Reply, Request},
};
use std::collections::BTreeMap;

const INDEX: &str = "launch:projects";
const REFRESH: Duration = Duration::from_secs(540);
const RETRY: Duration = Duration::from_secs(30);
const HISTORY: usize = 300;

static SCAN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn cache(service: &Service, request: CacheRequest) -> Result<Option<Value>, ErrorRecord> {
    match service
        .writer
        .submit(DbRequest::RuntimeCache(request))
        .await
        .map_err(storage_error)?
    {
        DbReply::RuntimeCache(value) => Ok(value),
        _ => Err(error("internal", "unexpected launch cache reply")),
    }
}

async fn recents(service: &Service) -> Result<Vec<Recent>, ErrorRecord> {
    match airship_engine::units::request(&service.writer, Request::Recents)
        .await
        .map_err(storage_error)?
    {
        Reply::Recents(rows) => Ok(rows),
        _ => Err(error("internal", "unexpected recents reply")),
    }
}

async fn saved(service: &Service) -> Result<Option<Vec<Project>>, ErrorRecord> {
    Ok(cache(
        service,
        CacheRequest::Get {
            key: INDEX.into(),
            version: None,
            max_age: u64::MAX,
        },
    )
    .await?
    .and_then(|value| serde_json::from_value(value).ok()))
}

async fn used(service: &Service) -> Result<Vec<(String, u64)>, ErrorRecord> {
    let Reply::Projects(projects) = airship_engine::units::request(
        &service.writer,
        Request::Locations(LocationQuery::Projects),
    )
    .await
    .map_err(storage_error)?
    else {
        return Err(error("internal", "unexpected project locations reply"));
    };
    let history = units::history(service, None).await?;
    let mut used: Vec<(String, u64)> = projects
        .into_iter()
        .chain(history.iter().filter_map(|row| {
            Some((
                row.record["cwd"].as_str()?.to_owned(),
                row.record["closed"].as_u64().unwrap_or(0),
            ))
        }))
        .filter(|(cwd, _)| !Path::new(cwd).starts_with(&service.home))
        .collect();
    if let Some(context) = &service.units {
        let environment: BTreeMap<String, String> = std::env::vars().collect();
        let adapters: Vec<_> = context.read_adapters.values().copied().collect();
        let histories = tokio::task::spawn_blocking(move || {
            adapters
                .into_iter()
                .flat_map(|adapter| {
                    adapter.project_history(&adapter.config_home(&environment), HISTORY)
                })
                .collect::<Vec<_>>()
        })
        .await
        .map_err(|failure| error("internal", failure.to_string()))?;
        used.extend(histories);
    }
    Ok(used)
}

async fn rebuild(
    service: &Service,
    home: &Path,
    used: Vec<(String, u64)>,
) -> Result<Vec<Project>, ErrorRecord> {
    let _scan = SCAN.lock().await;
    let root = home.to_owned();
    let index =
        tokio::task::spawn_blocking(move || projects::index(&root, &used, Limits::default()))
            .await
            .map_err(|failure| error("internal", failure.to_string()))?;
    if saved(service).await?.as_ref() != Some(&index) {
        cache(
            service,
            CacheRequest::Put {
                key: INDEX.into(),
                version: String::new(),
                data: serde_json::to_value(&index)
                    .map_err(|failure| error("internal", failure.to_string()))?,
            },
        )
        .await?;
    }
    Ok(index)
}

pub(super) async fn list(
    service: &Service,
    home: &Path,
    refresh: bool,
) -> Result<(Vec<Project>, Vec<Recent>), ErrorRecord> {
    let index = if refresh { None } else { saved(service).await? };
    let mut index = match index {
        Some(index) => index,
        None => rebuild(service, home, used(service).await?).await?,
    };
    let recents = recents(service).await?;
    let root = home.to_owned();
    tokio::task::spawn_blocking(move || {
        projects::merge(&root, &mut index, &recents);
        (index, recents)
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))
}

pub(super) async fn projects(service: &Service, invocation: &Invocation) -> DispatchResult {
    let home = home()?;
    let (index, recents) = list(service, &home, flag(invocation, "refresh")).await?;
    let recents: BTreeMap<&str, &Recent> = recents
        .iter()
        .map(|recent| (recent.cwd.as_str(), recent))
        .collect();
    let rows: Vec<Value> = index
        .into_iter()
        .map(|project| {
            let mut row = json!(project);
            row["host"] = json!(service.host);
            if let Some(recent) = recents.get(project.path.as_str()) {
                row["last"] = json!({"runtime": recent.runtime, "account": recent.account,
                    "model": recent.model, "effort": recent.effort});
            }
            row
        })
        .collect();
    Ok((json!({"projects": rows}), None))
}

fn home() -> Result<PathBuf, ErrorRecord> {
    airship_engine::paths::account_home()
        .and_then(|home| home.canonicalize())
        .map_err(|failure| error("invalid_value", failure.to_string()))
}

fn label(runtime: &str) -> String {
    let mut letters = runtime.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

pub(super) async fn options(service: &Service) -> DispatchResult {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "runtime context is unavailable"))?;
    let document = document::Document::load(&service.home)?;
    let mut config = document::defaults("")?;
    document::merge(&mut config, &document.raw);
    let resolved = document.resolved(Some(&service.host), "", &service.home)?;
    let host = &document.raw["hosts"][&service.host];
    let Reply::Capacity { used, reserved, .. } =
        airship_engine::units::request(&service.writer, Request::Capacity)
            .await
            .map_err(storage_error)?
    else {
        return Err(error("internal", "unexpected capacity reply"));
    };
    let test = std::env::var("AIRSHIP_TEST").as_deref() == Ok("1");
    let mut agents = Vec::new();
    let mut roster_at = None;
    for (runtime, adapter) in context
        .read_adapters
        .iter()
        .filter(|(name, _)| roster::visible(name, test))
    {
        let (tools, mut models, at) = runtime_cmds::saved_roster(service, runtime).await?;
        roster_at = roster_at.max(at);
        let settings = &resolved["models"][runtime];
        for id in settings["extra"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            models.include_configured(id, settings["windows"][id].as_u64());
        }
        let defaults =
            roster::defaults_row(&config, &service.host, runtime, "agent", *adapter, &models)?;
        runtime_cmds::include_provider_models(service, &resolved, *adapter, &mut models).await?;
        let rows: Vec<Value> = models
            .models
            .iter()
            .map(|model| {
                let mut row = json!({"id": model.id, "label": model.label, "efforts": model.efforts,
                    "default_effort": model.default_effort, "hidden": model.hidden});
                if let Some(window) = model.window {
                    row["window"] = json!(window);
                }
                if model.provider.is_some() {
                    row["provider"] = json!(model.provider);
                    row["provider_name"] = json!(model.provider_name);
                }
                row
            })
            .collect();
        for (account, default, identity) in
            runtime_cmds::launch_accounts(service, runtime, *adapter).await?
        {
            let signed_in = if account.home.is_none() && tools["logged_in"].is_boolean() {
                tools["logged_in"].clone()
            } else {
                json!(identity)
            };
            agents.push(json!({
                "runtime": runtime, "account": account.id, "default": default,
                "label": label(runtime),
                "installed": tools["installed"], "signed_in": signed_in,
                "version": tools["version"], "default_model": defaults["model"],
                "default_provider": defaults["provider"],
                "default_effort": defaults["effort"], "models": rows,
            }));
        }
    }
    let last = recents(service).await?.into_iter().next().map(|recent| {
        json!({"cwd": recent.cwd, "runtime": recent.runtime, "account": recent.account,
            "model": recent.model, "effort": recent.effort})
    });
    let accepts = host
        .get("accepts")
        .cloned()
        .unwrap_or_else(|| json!(["agent", "lane", "orchestrator"]));
    Ok((
        json!({"hosts": [{
            "host": service.host, "reachable": true, "accepts": accepts,
            "capacity": {"slots": host["slots"].as_u64().unwrap_or(2), "used": used + reserved},
            "agents": agents, "last": last, "roster_at": roster_at,
        }]}),
        None,
    ))
}

async fn index(service: &Service) {
    if let (Ok(home), Ok(used)) = (home(), used(service).await) {
        let _ = rebuild(service, &home, used).await;
    }
}

async fn rosters(service: &Service) -> bool {
    runtime_cmds::refresh_rosters(service).await;
    let mut loaded = false;
    if let Some(context) = &service.units {
        for runtime in context.read_adapters.keys() {
            loaded |= runtime_cmds::saved_roster(service, runtime)
                .await
                .is_ok_and(|saved| saved.2.is_some());
        }
    }
    loaded
}

pub(super) async fn run(service: Arc<Service>) {
    let mut stop = service.stop.subscribe();
    let mut indexed: Option<tokio::time::Instant> = None;
    let mut retry = RETRY;
    while !*stop.borrow() {
        let maintenance = service
            .maintenance
            .load(std::sync::atomic::Ordering::Acquire);
        let work = async {
            if maintenance {
                tokio::time::sleep(Duration::from_secs(5)).await;
                return;
            }
            if indexed.is_none_or(|at| at.elapsed() >= REFRESH) {
                index(&service).await;
                indexed = Some(tokio::time::Instant::now());
            }
            if rosters(&service).await {
                retry = RETRY;
                tokio::time::sleep(REFRESH).await;
            } else {
                tokio::time::sleep(retry).await;
                retry = (retry * 2).min(REFRESH);
            }
        };
        if let Left(_) = race(stop.changed(), work).await {
            break;
        }
    }
}
