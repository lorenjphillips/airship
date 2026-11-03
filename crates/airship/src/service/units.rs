use super::*;
use airship_engine::{
    framework::Loader,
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

pub struct Context {
    pub observers: super::observations::Observers,
    pub launcher: Launcher,
    pub framework: String,
    pub gate: Arc<tokio::sync::Mutex<()>>,
    pub move_input_gate: Arc<tokio::sync::Mutex<()>>,
    reconciled: std::sync::Mutex<Option<std::time::Instant>>,
    audit: Arc<std::sync::Mutex<super::audit::Stable>>,
    pub(super) authority: tokio::sync::Mutex<Option<(u64, Vec<ManagedRoot>)>>,
    snapshot: tokio::sync::Mutex<Option<(u64, Arc<Snapshot>)>>,
    pub runtimes: BTreeMap<String, Arc<dyn Runtime + Send + Sync>>,
    pub read_adapters: BTreeMap<String, airship_engine::runtimes::ReadAdapter>,
}
fn unit_error(failure: storage::Error) -> ErrorRecord {
    match failure {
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
        move_input_gate: Default::default(),
        reconciled: Default::default(),
        audit: Default::default(),
        authority: Default::default(),
        snapshot: Default::default(),
        runtimes,
        read_adapters: BTreeMap::from([
            (
                "claude".into(),
                airship_engine::runtimes::ReadAdapter::Claude,
            ),
            ("stub".into(), airship_engine::runtimes::ReadAdapter::Claude),
            ("codex".into(), airship_engine::runtimes::ReadAdapter::Codex),
        ]),
    })
}
pub(super) async fn snapshot(service: &Service) -> Result<Snapshot, ErrorRecord> {
    match units::request(&service.writer, Request::Read)
        .await
        .map_err(unit_error)?
    {
        Reply::Snapshot(snapshot) => Ok(snapshot),
        _ => Err(error("internal", "unexpected unit snapshot")),
    }
}

pub(super) async fn background_revision(service: &Service) -> Result<u64, ErrorRecord> {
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

pub(super) async fn shared_snapshot(service: &Service) -> Result<Arc<Snapshot>, ErrorRecord> {
    let Some(context) = service.units.as_ref() else {
        return snapshot(service).await.map(Arc::new);
    };
    let mut cached = context.snapshot.lock().await;
    let revision = background_revision(service).await?;
    if let Some((_, snapshot)) = cached.as_ref().filter(|(saved, _)| *saved == revision) {
        return Ok(snapshot.clone());
    }
    let snapshot = Arc::new(snapshot(service).await?);
    *cached = Some((revision, snapshot.clone()));
    Ok(snapshot)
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
    view: units::view::Snapshot,
) -> Result<(Vec<Value>, Vec<Value>), ErrorRecord> {
    public_rows(
        service,
        view.units
            .into_iter()
            .map(|row| (std::borrow::Cow::Owned(row.unit), row.value)),
        view.history,
    )
    .await
}

pub(super) async fn public_shared_view(
    service: &Service,
    view: Arc<units::view::Snapshot>,
) -> Result<(Vec<Value>, Vec<Value>), ErrorRecord> {
    public_rows(
        service,
        view.units
            .iter()
            .map(|row| (std::borrow::Cow::Borrowed(&row.unit), row.value.clone())),
        view.history.clone(),
    )
    .await
}

async fn public_rows<'a>(
    service: &Service,
    rows: impl Iterator<Item = (std::borrow::Cow<'a, units::Unit>, Value)> + Send,
    history: Vec<Value>,
) -> Result<(Vec<Value>, Vec<Value>), ErrorRecord> {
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
    let mut frameworks = BTreeMap::new();
    let mut values = Vec::new();
    for (unit, mut value) in rows {
        super::lane_run::decorate(service, &unit, &mut value)?;
        super::moves::decorate_records(&unit, &mut value, &records);
        if !frameworks.contains_key(&unit.spec.framework) {
            frameworks.insert(
                unit.spec.framework.clone(),
                super::session_cmds::framework_status(service, &unit).await?,
            );
        }
        if let Some(extras) = frameworks.get(&unit.spec.framework) {
            value["framework"] = extras["units"][&unit.name].clone();
        }
        if let Some(adapter) = service
            .units
            .as_ref()
            .and_then(|context| context.read_adapters.get(&unit.spec.runtime))
        {
            value["attachment_support"] = adapter.attachment_support();
        }
        values.push(value);
    }
    Ok((values, history))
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
    writer: Arc<Writer>,
    scope: identity::CallbackScope,
    restrictions: identity::Restrictions,
    job_id: String,
    cancelled: watch::Receiver<bool>,
}
struct ResolvedStart {
    spec: Spec,
    name: Option<String>,
    framework: airship_engine::framework::Framework,
    brief_context: Value,
    role: String,
}
fn resolve(
    home: &Path,
    active_framework: &str,
    runtimes: &BTreeMap<String, Arc<dyn Runtime + Send + Sync>>,
    host: &str,
    parent: Option<String>,
    invocation: &Invocation,
    authority: ResolverAuthority,
) -> Result<ResolvedStart, ErrorRecord> {
    if !flag(invocation, "worktree")
        && ["base", "branch"]
            .iter()
            .any(|key| option(invocation, key).is_some())
    {
        return Err(error("bad_args", "--base and --branch require --worktree"));
    }
    let raw = raw_config(home)?;
    let host_config = &raw["hosts"][host];
    let mut loader = Loader::new(home);
    loader.native_modes = airship_framework_default::NATIVE_MODES
        .iter()
        .copied()
        .collect();
    loader.bundled = airship_framework_default::RESOURCES
        .iter()
        .map(|resource| (resource.path, resource.bytes))
        .collect();
    loader.setting_overrides = raw["framework_settings"].clone();
    let framework = loader.active(
        raw["framework"].as_str().unwrap_or(active_framework),
        &raw["framework_overrides"],
    );
    if let Some(failure) = &framework.failure {
        return Err(error(&failure.code, &failure.message));
    }
    let requested = text(invocation, "role");
    let role = framework.roles.get(requested);
    if role.is_none() && !["agent", "lane", "orchestrator"].contains(&requested) {
        return Err(error("role_not_found", "unknown framework role"));
    }
    let kind = role.map(|role| role.kind.as_str()).unwrap_or(requested);
    if invocation.command == CommandId::Lane && kind != "lane" {
        return Err(error("role_refused", "lane requires a lane role"));
    }
    if invocation.command != CommandId::Lane
        && role.is_some_and(|role| role.run.is_some() || role.kind == "lane")
    {
        return Err(error(
            "role_refused",
            "runner roles must use the lane command",
        ));
    }
    if host_config["accepts"]
        .as_array()
        .is_some_and(|accepts| !accepts.iter().any(|value| value == kind))
    {
        return Err(error("no_capacity", "host does not accept this role"));
    }
    if let Some(needs) = role
        .and_then(|role| role.fields.get("needs"))
        .and_then(|needs| needs["host_tags"].as_array())
    {
        let available = host_config["tags"].as_array();
        if needs
            .iter()
            .any(|required| available.is_none_or(|tags| !tags.contains(required)))
        {
            return Err(error(
                "no_capacity",
                "host does not satisfy the role's required tags",
            ));
        }
    }
    let runtime = option(invocation, "runtime")
        .or_else(|| role.and_then(|role| role.runtime.clone()))
        .or_else(|| {
            raw["defaults"][format!("{kind}_runtime")]
                .as_str()
                .map(String::from)
        })
        .or_else(|| Some("claude".into()))
        .ok_or_else(|| error("runtime_not_installed", "runtime is unavailable"))?;
    if !runtimes.contains_key(&runtime)
        && !(runtime == "none" && role.is_some_and(|role| role.run.is_some()))
    {
        return Err(error(
            "runtime_not_installed",
            "runtime adapter is unavailable",
        ));
    }
    let host_mode = host_config["permissions"]["mode"].as_str().unwrap_or("ask");
    let permissions = option(invocation, "permissions").unwrap_or_else(|| host_mode.into());
    if rank(&permissions)
        .zip(rank(host_mode))
        .is_none_or(|(unit, host)| unit > host)
    {
        return Err(error(
            "permissions_exceed_host",
            "unit permissions exceed host policy",
        ));
    }
    let cwd = airship_engine::paths::account_home()
        .and_then(|home| {
            airship_engine::paths::working_directory(
                &home,
                option(invocation, "cwd").as_deref(),
                &std::env::current_dir()?,
            )
        })
        .map_err(|failure| {
            let mut failure = error(
                "invalid_value",
                format!("Working folder unavailable: {failure}"),
            );
            failure.hint = Some(
                "Choose an existing folder on the selected host, or use ~ for its home.".into(),
            );
            failure
        })?;
    let prompt = if let Some(path) = option(invocation, "prompt_file") {
        let mut body = String::new();
        std::fs::File::open(path)
            .and_then(|file| file.take(16 * 1024 * 1024 + 1).read_to_string(&mut body))
            .map_err(|failure| error("invalid_value", failure.to_string()))?;
        if body.len() > 16 * 1024 * 1024 {
            return Err(error("content_too_large", "prompt exceeds 16 MiB"));
        }
        Some(body)
    } else {
        option(invocation, "prompt")
    };
    if let Some(prompt) = &prompt
        && units::answer_forgery(prompt)
    {
        return Err(error("answer_forgery", "reserved answer marker"));
    }
    let mut capabilities = BTreeSet::new();
    if kind == "orchestrator" {
        capabilities.extend(["refresh", "inbox", "restart", "ask"].map(String::from));
    }
    if let Some(values) = option(invocation, "cap") {
        for value in values.split(',') {
            if let Some(cap) = value.strip_prefix('+') {
                if !["refresh", "inbox", "restart"].contains(&cap) {
                    return Err(error("invalid_value", "unknown capability"));
                }
                if kind != "agent" {
                    return Err(error(
                        "invalid_value",
                        "capability additions require an agent role",
                    ));
                }
                capabilities.insert(cap.into());
            } else if let Some(cap) = value.strip_prefix('-') {
                capabilities.remove(cap);
            } else {
                return Err(error("invalid_value", "capability requires + or -"));
            }
        }
    }
    let mut tags = BTreeMap::new();
    if role.is_some() {
        tags.insert("role".into(), requested.into());
    }
    if let Some(values) = invocation.arguments.get("tag").and_then(Value::as_array) {
        for value in values.iter().filter_map(Value::as_str) {
            let (key, value) = value
                .split_once('=')
                .ok_or_else(|| error("invalid_value", "tag requires key=value"))?;
            tags.insert(key.into(), value.into());
        }
    }
    if option(invocation, "name").is_some_and(|name| !units::valid_name(&name)) {
        return Err(error("invalid_value", "invalid unit name"));
    }
    if let Some(tier) = option(invocation, "tier") {
        framework
            .require_tier(&tier)
            .map_err(|failure| error(&failure.code, failure.message))?;
    }
    let mut resolved = json!({});
    if let Some(entry) = framework
        .entry_point(&format!(
            "/roles/{}/resolve",
            requested.replace('~', "~0").replace('/', "~1")
        ))
        .map_err(|failure| error(&failure.code, failure.message))?
    {
        if invocation.options.get("dry_run") == Some(&Value::Bool(true)) {
            return Err(error(
                "framework_hook_failed",
                "This role requires executable resolution, which is unavailable in dry runs.",
            ));
        }
        let python = host_config["frameworks"]["python"]
            .as_str()
            .or_else(|| raw["frameworks"]["python"].as_str())
            .map(PathBuf::from);
        let context = super::framework::context(home, host, python)?;
        let label = framework.document["name"]
            .as_str()
            .unwrap_or("framework")
            .to_owned();
        let mut scope = authority.scope;
        scope.framework_label = label;
        let request = json!({"api":1,"hook":"role.resolve","id":requested,"dry_run":invocation.options.get("dry_run")==Some(&Value::Bool(true)),"now":SystemClock.now(),"core":{"version":env!("CARGO_PKG_VERSION")},"framework":{"name":framework.document["name"],"version":framework.document["version"],"dir":entry.directory},"host":{"id":host},"settings":framework.values,"state":{},"input":{"role":requested,"ref":text(invocation,"ref"),"flags":invocation.arguments,"caller":{"unit":parent,"kind":if parent.is_some(){"unit"}else{"external"},"cwd":option(invocation,"cwd").unwrap_or_else(||".".into()),"repo":{}}}});
        resolved = super::framework::dispatch(
            &authority.writer,
            &context,
            super::framework::Hook {
                entry: &entry,
                hook: "role.resolve",
                id: requested,
                job_id: authority.job_id,
                request,
                scope,
                restrictions: authority.restrictions,
                timeout: Duration::from_secs(60),
                cancelled: authority.cancelled,
            },
        )?
        .value();
        if !resolved.is_object() {
            return Err(error(
                "framework_hook_failed",
                "role resolver result must be an object",
            ));
        }
    }
    let mut invocation = invocation.clone();
    for key in ["tier", "weight"] {
        if !invocation.arguments.contains_key(key)
            && let Some(value) = resolved.get(key)
        {
            if !value.is_string() {
                return Err(error(
                    "framework_hook_failed",
                    "invalid role resolver field",
                ));
            }
            invocation.arguments.insert(key.into(), value.clone());
        }
    }
    if resolved.get("cwd").is_some_and(|value| !value.is_null()) {
        return Err(error(
            "invalid_value",
            "resolver workspace provisioning is unavailable",
        ));
    }
    let invocation = &invocation;
    let resolved_name = resolved
        .get("name")
        .and_then(Value::as_str)
        .map(String::from);
    if let Some(needs) = resolved["needs"]["host_tags"].as_array()
        && needs.iter().any(|required| {
            host_config["tags"]
                .as_array()
                .is_none_or(|tags| !tags.contains(required))
        })
    {
        return Err(error(
            "no_capacity",
            "host does not satisfy the resolver's required tags",
        ));
    }

    let tier = option(invocation, "tier").or_else(|| role.and_then(|role| role.tier.clone()));
    let resolved_tier = if let Some(tier) = &tier {
        Some(
            framework
                .require_tier(tier)
                .map_err(|failure| error(&failure.code, failure.message))?,
        )
    } else {
        None
    };
    let framework_tier = resolved_tier.map(|tier| {
        json!({runtime.clone():{
            "model":tier.model.get(&runtime).or_else(||tier.model.get("*")),
            "effort":tier.effort.get(&runtime).or_else(||tier.effort.get("*"))
        }})
    });
    let provider_id = airship_engine::runtimes::providers::resolve_id(
        &raw,
        host,
        &runtime,
        kind,
        tier.as_deref(),
        option(invocation, "provider").as_deref(),
        role.and_then(|role| role.fields.get("provider"))
            .and_then(Value::as_str),
    );
    let provider = if let Some(id) = provider_id {
        let adapter = runtimes
            .get(&runtime)
            .ok_or_else(|| error("provider_unsupported", "runtime has no provider adapter"))?
            .read_adapter();
        if !airship_engine::runtimes::providers::supports(adapter) {
            return Err(error(
                "provider_unsupported",
                "runtime does not support custom providers",
            ));
        }
        let config = airship_engine::config::document::Document::load(home)?.resolved(
            Some(host),
            "",
            home,
        )?;
        let provider = airship_engine::runtimes::providers::configured(&config)?
            .remove(&id)
            .ok_or_else(|| error("provider_not_found", "provider metadata is not configured"))?;
        if provider.wire_api != "responses" {
            return Err(error(
                "provider_unsupported",
                "runtime requires a Responses API provider",
            ));
        }
        Some(
            serde_json::to_value(provider)
                .map_err(|_| error("internal", "provider serialization failed"))?,
        )
    } else {
        None
    };
    let mut model_config = raw.clone();
    if provider.is_some() {
        if let Some(models) = model_config["models"][&runtime].as_object_mut() {
            models.remove("windows");
        }
        if let Some(models) = model_config["hosts"][host]["models"][&runtime].as_object_mut() {
            models.remove("windows");
        }
    }
    let overrides = airship_engine::config::models::Overrides {
        model: option(invocation, "model"),
        effort: option(invocation, "effort"),
        context: option(invocation, "ctx_limit")
            .as_deref()
            .map(airship_engine::config::models::Limit::parse)
            .transpose()?,
        environment_context: std::env::var("AIRSHIP_CTX_LIMIT")
            .ok()
            .as_deref()
            .map(airship_engine::config::models::Limit::parse)
            .transpose()?,
    };
    let resolution = airship_engine::runtimes::roster::resolve_launch(
        airship_engine::config::models::Request {
            config: &model_config,
            host,
            runtime: &runtime,
            role: kind,
            tier: tier.as_deref(),
            framework_tier: framework_tier.as_ref(),
            overrides: &overrides,
            saved: None,
            moving: false,
            policy: airship_engine::config::models::RuntimePolicy {
                efforts: &[
                    overrides.effort.as_deref(),
                    resolved_tier
                        .and_then(|tier| tier.effort.get(&runtime).or_else(|| tier.effort.get("*")))
                        .map(String::as_str),
                    raw["models"][&runtime][kind]["effort"].as_str(),
                    host_config["models"][&runtime][kind]["effort"].as_str(),
                    raw["models"][&runtime]["default"]["effort"].as_str(),
                    host_config["models"][&runtime]["default"]["effort"].as_str(),
                    tier.as_ref()
                        .and_then(|tier| raw["tiers"][tier][&runtime]["effort"].as_str()),
                    tier.as_ref()
                        .and_then(|tier| host_config["tiers"][tier][&runtime]["effort"].as_str()),
                ]
                .into_iter()
                .flatten()
                .map(String::from)
                .collect::<Vec<_>>(),
                default_percent: None,
                window: None,
                window_source: "unknown",
                ceiling: None,
                roster: &[],
            },
        },
        runtimes
            .get(&runtime)
            .filter(|_| provider.is_none())
            .map(|runtime| runtime.read_adapter()),
    )?;
    let model = resolution.saved.model;
    let effort = resolution.saved.effort;
    let inputs = units::Inputs {
        ctx_limit: resolution.context_limit,
        ctx_window: resolution.window,
        ctx_limit_source: resolution.saved.context_source,
        window_source: Some(resolution.window_source),
        model_source: Some(resolution.saved.model_source),
        effort_source: Some(resolution.saved.effort_source),
        runtime_capabilities: runtimes
            .get(&runtime)
            .map(|runtime| runtime.capabilities())
            .unwrap_or_default(),
    };
    let entropy = launch_id()?;
    let mut bytes = [0; 16];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&entropy[index * 2..index * 2 + 2], 16)
            .map_err(|failure| error("internal", failure.to_string()))?;
    }
    bytes[6] = (bytes[6] & 15) | 64;
    bytes[8] = (bytes[8] & 63) | 128;
    let hex = bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let session_id = option(invocation, "resume").unwrap_or_else(|| {
        format!(
            "{}-{}-{}-{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..]
        )
    });
    let environment = [
        "HOME",
        "PATH",
        "USER",
        "LOGNAME",
        "LANG",
        "LC_ALL",
        "TERM",
        "TMPDIR",
        "AIRSHIP_TEST_NO_SERVICES",
        "CLAUDE_CONFIG_DIR",
        "CODEX_HOME",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_RUNTIME_DIR",
        "XDG_CONFIG_DIRS",
        "XDG_DATA_DIRS",
    ]
    .iter()
    .filter_map(|key| std::env::var(key).ok().map(|value| ((*key).into(), value)))
    .chain([
        ("AIRSHIP_HOME".into(), home.display().to_string()),
        ("AIRSHIP_HOST".into(), host.into()),
        (
            "AIRSHIP_BIN".into(),
            std::env::current_exe()
                .map_err(|failure| error("internal", failure.to_string()))?
                .display()
                .to_string(),
        ),
    ])
    .collect();
    let runner = if let Some(entry) = framework
        .entry_point(&format!(
            "/roles/{}/run",
            requested.replace('~', "~0").replace('/', "~1")
        ))
        .map_err(|failure| error(&failure.code, failure.message))?
    {
        let python = host_config["frameworks"]["python"]
            .as_str()
            .or_else(|| raw["frameworks"]["python"].as_str())
            .map(PathBuf::from);
        let executable =
            std::env::current_exe().map_err(|failure| error("internal", failure.to_string()))?;
        let runner_path = std::env::join_paths(
            std::env::split_paths(&airship_engine::config::command_path(
                home,
                &std::env::var_os("PATH").unwrap_or_default(),
            )?)
            .map(|path| {
                if path.is_absolute() {
                    path
                } else {
                    cwd.join(path)
                }
            }),
        )
        .map_err(|failure| error("invalid_value", failure.to_string()))?;
        let runner_invocation = crate::framework_builtin::invocation(
            &entry,
            &executable,
            python.as_deref(),
            &runner_path,
        );
        let (argv, failure) = match runner_invocation {
            Ok(invocation) => (
                std::iter::once(invocation.program.display().to_string())
                    .chain(
                        invocation
                            .arguments
                            .iter()
                            .map(|arg| arg.to_string_lossy().into_owned()),
                    )
                    .collect(),
                None,
            ),
            Err(failure) if failure.code == "hook_interpreter_missing" => (
                vec!["/usr/bin/false".into()],
                Some(
                    json!({"status":"failed","summary":failure.message,"error":{"code":failure.code,"hint":failure.hint},"chips":[],"links":[],"blocked":[],"assumed":[],"denied":[],"data":{}}),
                ),
            ),
            Err(failure) => return Err(error(&failure.code, failure.message)),
        };
        let login_shell = if role
            .is_some_and(|role| role.fields.get("login_shell") == Some(&Value::Bool(true)))
        {
            let shell = std::env::var("SHELL")
                .map_err(|_| error("invalid_value", "login shell is unavailable"))?;
            if !Path::new(&shell).is_absolute() {
                return Err(error("invalid_value", "login shell must be absolute"));
            }
            Some(shell)
        } else {
            None
        };
        Some(units::Runner {
            argv,
            directory: entry.directory.display().to_string(),
            login_shell,
            failure,
            specification: json!({"role":requested,"kind":kind,"ref":text(invocation,"ref"),"flags":invocation.arguments,"vars":resolved["vars"],"runtime":runtime,"model":model,"effort":effort,"tier":tier,"ctx_limit":null,"weight":option(invocation,"weight"),"settings":framework.values,"framework":framework.identity,"repo":resolved["repo"],"branch":resolved["branch"],"base":resolved["base"]}),
        })
    } else {
        None
    };
    let session_id = runner.is_none().then_some(session_id);
    let brief_config = airship_engine::config::document::Document::load(home)?.resolved(
        Some(host),
        "operator",
        home,
    )?;
    let mut brief_context = units::brief::context(&framework, &brief_config, host, home);
    brief_context["unit"]["runtime"] = json!(runtime);
    brief_context["unit"]["role"] = json!(requested);
    brief_context["unit"]["kind"] = json!(kind);
    brief_context["unit"]["dir"] = json!(cwd);
    brief_context["unit"]["parent"] = json!(parent);
    brief_context["unit"]["caps"] = json!({"refresh":capabilities.contains("refresh"),"inbox":capabilities.contains("inbox"),"restart":capabilities.contains("restart")});
    brief_context["runtime"][&runtime] = json!(true);
    brief_context["permission"] = json!({"mode":permissions,"ask":permissions=="ask","auto":permissions=="auto","unattended":permissions=="unattended"});
    brief_context["ref"] = json!(text(invocation, "ref"));
    brief_context["goal"] = json!(prompt.as_deref().unwrap_or(""));
    brief_context["vars"] = resolved
        .get("vars")
        .cloned()
        .unwrap_or_else(|| json!({"title":text(invocation,"ref"),"branch":"","base":""}));
    if let Some(repo) = resolved.get("repo") {
        brief_context["repo"] = repo.clone();
    }
    Ok(ResolvedStart {
        spec: Spec {
            worktree: None,
            runner,
            socket: String::new(),
            inputs,
            role: kind.into(),
            runtime,
            cwd: cwd.display().to_string(),
            tier,
            weight: option(invocation, "weight").or_else(|| {
                role.and_then(|role| {
                    role.fields
                        .get("weight")
                        .and_then(Value::as_str)
                        .map(String::from)
                })
            }),
            model: model.clone(),
            effort: effort.clone(),
            permissions: permissions.clone(),
            permission_override: option(invocation, "permissions"),
            framework: framework.identity.clone(),
            parent,
            tags,
            capabilities,
            oneshot: kind == "lane",
            launch: LaunchSpec {
                move_trust: None,
                unit: String::new(),
                cwd: cwd.display().to_string(),
                unit_dir: String::new(),
                mode: "tui".into(),
                model,
                provider,
                effort,
                permission: permissions,
                allow: Vec::new(),
                brief: None,
                prompt,
                session_id,
                resume_id: option(invocation, "resume"),
                skills_dir: None,
                extra_dirs: Vec::new(),
                env: environment,
            },
        },
        name: resolved_name,
        framework,
        brief_context,
        role: requested.to_owned(),
    })
}
pub(super) async fn adoption_spec(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
) -> Result<Spec, ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let home = service.home.clone();
    let host = service.host.clone();
    let framework = context.framework.clone();
    let runtimes = context.runtimes.clone();
    let invocation = invocation.clone();
    let authority = ResolverAuthority {
        writer: service.writer.clone(),
        scope: identity::CallbackScope {
            framework_label: "framework".into(),
            served: None,
        },
        restrictions: caller.restrictions().clone(),
        job_id: format!("helper-{}", units::new_launch_id().map_err(storage_error)?),
        cancelled: service.stop.subscribe(),
    };
    tokio::task::spawn_blocking(move || {
        let resolved = resolve(
            &home,
            &framework,
            &runtimes,
            &host,
            None,
            &invocation,
            authority,
        )?;
        let mut spec = resolved.spec;
        spec.launch.brief = Some(
            units::brief::compose(
                &resolved.framework,
                &resolved.role,
                &spec.role,
                &resolved.brief_context,
            )
            .map_err(|failure| error(&failure.code, failure.message))?,
        );
        Ok(spec)
    })
    .await
    .map_err(|_| error("internal", "adoption resolution failed"))?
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
        .into_iter()
        .find(|unit| &unit.id == unit_id && &unit.launch_id == launch_id && unit.closed.is_none())
        .ok_or_else(|| error("caller_unverified", "served unit unavailable"))?;
    Ok(Some(identity::ServedUnit {
        origin_host: None,
        unit_id: unit.id,
        launch_id: unit.launch_id,
        parent: unit.spec.parent,
    }))
}

fn launch_id() -> Result<String, ErrorRecord> {
    units::new_launch_id().map_err(unit_error)
}

pub async fn dispatch(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    let mutation = matches!(
        invocation.command,
        CommandId::Start
            | CommandId::Lane
            | CommandId::LaneRun
            | CommandId::Stop
            | CommandId::Restart
            | CommandId::Close
    );
    if mutation && caller.restrictions().read_only {
        return Err(error(
            "operator_only",
            "read-only callers cannot change unit lifecycle",
        ));
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context is unavailable"))?;
    if !mutation {
        let snapshot = snapshot(service).await?;
        let active: Vec<_> = snapshot
            .units
            .iter()
            .filter(|unit| unit.closed.is_none())
            .collect();
        let data = match invocation.command {
            CommandId::Ls => {
                let role = text(invocation, "role");
                let mut observed = Vec::new();
                for unit in active.into_iter().filter(|unit| {
                    (role.is_empty() || unit.spec.role == role)
                        && (!flag(invocation, "dead") || unit.phase == "stopped")
                }) {
                    observed.push(super::observations::public_unit(service, unit).await?);
                }
                json!({"units": observed, "other": []})
            }
            CommandId::Show => {
                let name = target(service, text(invocation, "target"))?;
                let unit = units::resolve_target(&snapshot.units, name)
                    .filter(|unit| unit.closed.is_none())
                    .ok_or_else(|| error("unit_not_found", "unit was not found"))?;
                let observed = super::observations::public_unit(service, unit).await?;
                let dir = context.launcher.paths.home().join("units").join(&unit.name);
                let mut spec = serde_json::to_value(&unit.spec.launch)
                    .map_err(|failure| error("internal", failure.to_string()))?;
                spec["role"] = json!(unit.spec.role);
                spec["runtime"] = observed["runtime"].clone();
                spec["tags"] = json!(unit.spec.tags);
                spec["owns_worktree"] = json!(units::worktree::owned_path(&unit.spec).is_some());
                spec["branch"] = unit
                    .spec
                    .worktree
                    .as_ref()
                    .map(|intent| json!(intent.branch))
                    .or_else(|| {
                        unit.spec
                            .runner
                            .as_ref()
                            .map(|runner| runner.specification["worktree"]["branch"].clone())
                    })
                    .unwrap_or(Value::Null);
                for (key, value) in serde_json::to_value(&unit.spec.inputs)
                    .map_err(|_| error("internal", "launch inputs serialization failed"))?
                    .as_object()
                    .into_iter()
                    .flatten()
                {
                    spec[key] = value.clone();
                }
                super::delivery::reconcile(service, unit).await?;
                let DbReply::Status(status) = service
                    .writer
                    .submit(DbRequest::ReadStatus)
                    .await
                    .map_err(storage_error)?
                else {
                    return Err(error("internal", "unexpected status reply"));
                };
                let mut decisions = Vec::new();
                for decision in status.decisions.iter().filter(|decision| matches!(&decision.input.asker,Asker::Unit {unit:asker} if asker==&unit.id || asker==&unit.name)) {
                    decisions.push(super::delivery::public_decision(service, decision).await?);
                }
                json!({"unit":observed,"exit":observed["exit"],"finished":observed["finished"],"spec":spec,"decisions":decisions,"exec":{},"result":observed["result"],"paths":{"unit_dir":dir,"state":context.launcher.paths.database(),"handoff":dir.join("handoff.md"),"log":dir.join("log")},"history":snapshot.history.iter().filter(|row|row.record["name"]==name).take(5).map(|row|&row.record).collect::<Vec<_>>()})
            }
            CommandId::HistoryLs => {
                let name = text(invocation, "name");
                let limit = text(invocation, "limit")
                    .parse::<usize>()
                    .unwrap_or(20)
                    .min(1000);
                json!({"records":snapshot.history.into_iter().filter(|row|name.is_empty()||row.record["name"]==name).take(limit).map(|row|row.record).collect::<Vec<_>>()})
            }
            _ => return Err(error("bad_args", "unknown unit read")),
        };
        return Ok((data, None));
    }
    caller
        .require_verified()
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
    let key = key.ok_or_else(|| error("bad_args", "mutation requires request key"))?;
    let key = RequestKey {
        random: key.random,
        issued_at: key.issued_at,
    };
    let command = match invocation.command {
        CommandId::Start | CommandId::Lane | CommandId::LaneRun => "start",
        CommandId::Stop => "stop",
        CommandId::Restart => "restart",
        CommandId::Close => "close",
        _ => return Err(error("bad_args", "unknown unit mutation")),
    };
    let policy_revision = super::framework::policy(service).await?;
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(unit_error)?
        .at_policy(policy_revision);
    let dry_run = invocation.options.get("dry_run") == Some(&Value::Bool(true));
    if !dry_run {
        let replay = units::request(
            &service.writer,
            Request::Replay {
                authorization: authorization.clone(),
                generation: service.generation.clone(),
                key: key.clone(),
                command: command.into(),
                payload: serde_json::to_value(invocation)
                    .map_err(|failure| error("internal", failure.to_string()))?,
            },
        )
        .await
        .map_err(unit_error)?;
        match replay {
            Reply::Missing => {}
            Reply::Complete {
                operation_id,
                result,
            } => return Ok((result, Some(receipt(service, operation_id).await?))),
            Reply::Accepted { unit, .. } => {
                let mut receipt = receipt(service, unit.operation_id.clone()).await?;
                receipt.job = Some(unit.operation_id.clone());
                return Ok((Value::Null, Some(receipt)));
            }
            _ => return Err(error("internal", "unexpected replay reply")),
        }
    }
    if command == "restart"
        && (flag(invocation, "fresh") || option(invocation, "message").is_some())
    {
        return Err(error(
            "invalid_value",
            "Restart with --fresh or --message is unavailable; omit these flags.",
        ));
    }
    airship_engine::framework::jobs::request(
        &service.writer,
        airship_engine::framework::jobs::Request::Admission {
            authorization: authorization.clone(),
            generation: service.generation.clone(),
            key: key.clone(),
        },
    )
    .await
    .map_err(unit_error)?;
    let mut resolved_name = None;
    let mut brief = None;
    let mut spec = if invocation.command == CommandId::LaneRun {
        Some(super::lane_run::resolve(service, caller, invocation, &key).await?)
    } else if command == "start" {
        let home = context.launcher.paths.home().to_owned();
        let framework = context.framework.clone();
        let runtimes = context.runtimes.clone();
        let host = service.host.clone();
        let invocation = invocation.clone();
        let served = served_unit(service, caller).await?;
        let parent = served.as_ref().map(|unit| match &unit.origin_host {
            Some(origin) if origin != &service.host => format!("{origin}:{}", unit.unit_id),
            _ => unit.unit_id.clone(),
        });
        let authority = ResolverAuthority {
            writer: service.writer.clone(),
            scope: identity::CallbackScope {
                framework_label: "framework".into(),
                served,
            },
            restrictions: caller.restrictions().clone(),
            job_id: format!("helper-{}", key.random),
            cancelled: service.stop.subscribe(),
        };
        let resolved = tokio::task::spawn_blocking(move || {
            resolve(
                &home,
                &framework,
                &runtimes,
                &host,
                parent,
                &invocation,
                authority,
            )
        })
        .await
        .map_err(|failure| error("internal", failure.to_string()))??;
        resolved_name = resolved.name;
        brief = Some((resolved.framework, resolved.brief_context, resolved.role));
        Some(resolved.spec)
    } else {
        None
    };
    let _guard = context.gate.lock().await;
    caller
        .revalidate_with_helpers(
            &NativeProcessInspector,
            &scope(&service.host, service.uid, &service.current_roots().await?),
            &super::framework::roots(service).await?,
        )
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
    if super::framework::policy(service).await? != policy_revision {
        return Err(error(
            "busy",
            "authorization policy changed during resolution",
        ));
    }
    let name = if command == "start" {
        option(invocation, "name")
            .or(resolved_name)
            .unwrap_or_else(|| {
                format!(
                    "{}-{}",
                    spec.as_ref()
                        .map(|spec| spec.role.as_str())
                        .unwrap_or("unit"),
                    key.random.get(..8).unwrap_or("invalid")
                )
            })
    } else {
        let requested = target(service, text(invocation, "target"))?;
        units::resolve_target(&snapshot(service).await?.units, requested)
            .filter(|unit| unit.closed.is_none())
            .map(|unit| unit.name.clone())
            .ok_or_else(|| error("unit_not_found", "unit was not found"))?
    };
    if !units::valid_name(&name) {
        return Err(error("invalid_value", "invalid unit name"));
    }
    if invocation.command == CommandId::Start
        && let Some(spec) = &mut spec
    {
        super::worktrees::resolve(service, invocation, &name, spec).await?;
    }
    if let Some(spec) = &mut spec {
        spec.socket = match context.launcher.server.socket() {
            Socket::Name(name) => name.clone(),
            Socket::Path(path) => path.display().to_string(),
        };
        spec.launch.unit = name.clone();
        if let Some((framework, mut inputs, role)) = brief.take() {
            inputs["unit"]["dir"] = json!(spec.cwd);
            if let Some(intent) = &spec.worktree {
                inputs["vars"]["branch"] = json!(intent.branch);
                inputs["vars"]["base"] = json!(intent.base);
            }
            let unit_dir = context.launcher.paths.home().join("units").join(&name);
            inputs["unit"]["name"] = json!(name);
            inputs["unit"]["unit_dir"] = json!(unit_dir);
            inputs["unit"]["handoff_path"] = json!(unit_dir.join("handoff.md"));
            inputs["ctx_limit"] = json!(spec.inputs.ctx_limit);
            let kind = spec.role.clone();
            spec.launch.brief = Some(
                tokio::task::spawn_blocking(move || {
                    units::brief::compose(&framework, &role, &kind, &inputs)
                })
                .await
                .map_err(|failure| error("internal", failure.to_string()))?
                .map_err(|failure| error(&failure.code, failure.message))?,
            );
        }
        spec.launch.env.insert("AIRSHIP_UNIT".into(), name.clone());
    }
    let launch = launch_id()?;
    if let Some(spec) = &mut spec {
        let runtime = context
            .runtimes
            .get(&spec.runtime)
            .or_else(|| {
                spec.runner
                    .as_ref()
                    .and_then(|_| context.runtimes.values().next())
            })
            .ok_or_else(|| error("runtime_not_installed", "runtime adapter is unavailable"))?;
        if !units::plain::is_plain(spec) {
            runtime.configure_environment(
                &context.launcher.paths.home().join("units").join(&name),
                &mut spec.launch.env,
            );
        }
        let runtime = ConfiguredRuntime {
            runtime: runtime.clone(),
            limits: serde_json::to_value(&spec.inputs)
                .map_err(|_| error("internal", "launch inputs serialization failed"))?,
        };
        let session_id = Prepared::validate(
            &context.launcher.paths,
            &name,
            &launch,
            spec,
            &runtime,
            spec.launch.resume_id.is_some(),
        )
        .map_err(|failure| error(&failure.code, failure.message))?;
        spec.launch.session_id = session_id;
    }

    let raw = raw_config(context.launcher.paths.home())?;
    let host = &raw["hosts"][&service.host];
    if command == "restart" {
        let current = snapshot(service)
            .await?
            .units
            .into_iter()
            .find(|unit| unit.name == name && unit.closed.is_none())
            .ok_or_else(|| error("unit_not_found", "unit was not found"))?;
        if units::conversation::state(&service.writer, &current.id, &current.launch_id)
            .await
            .map_err(unit_error)?
            .unused_launch()
        {
            unused_native_session(service, &current).await?;
        }
        let mut saved = current.spec;
        if let Some(pending) = super::observations::policy::pending(
            service,
            &snapshot(service)
                .await?
                .units
                .into_iter()
                .find(|unit| unit.name == name && unit.closed.is_none())
                .ok_or_else(|| error("unit_not_found", "unit was not found"))?
                .id,
        )
        .await?
        .filter(|pending| pending.armed)
        {
            saved = pending.spec;
        }
        let host_mode = host["permissions"]["mode"].as_str().unwrap_or("ask");
        let requested = saved.permission_override.as_deref().unwrap_or(host_mode);
        let mode = if rank(requested)
            .zip(rank(host_mode))
            .is_some_and(|(unit, host)| unit <= host)
        {
            requested
        } else {
            host_mode
        };
        saved.permissions = mode.into();
        saved.launch.permission = mode.into();
        saved.launch.prompt = None;
        saved.inputs.runtime_capabilities = context
            .runtimes
            .get(&saved.runtime)
            .map(|runtime| runtime.capabilities())
            .unwrap_or_default();
        spec = Some(saved);
    }
    caller
        .revalidate(
            &NativeProcessInspector,
            &scope(&service.host, service.uid, &service.current_roots().await?),
        )
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(unit_error)?
        .at_policy(policy_revision);
    if command == "start"
        && let Some(spec) = spec.as_ref()
    {
        super::placement::admit(service, &spec.role, spec.weight.as_deref()).await?;
    }
    let begin = Begin {
        authorization,
        generation: service.generation.clone(),
        key,
        command: command.into(),
        payload: serde_json::to_value(invocation)
            .map_err(|failure| error("internal", failure.to_string()))?,
        name,
        spec: spec.map(Box::new),
        launch_id: launch.clone(),
        slots: host["slots"].as_u64().unwrap_or(2),
        heavy_slots: host["heavy_slots"].as_u64().unwrap_or(1),
        dry_run,
    };
    let accepted = units::request(&service.writer, Request::Begin(Box::new(begin)))
        .await
        .map_err(unit_error)?;
    match accepted {
        Reply::Complete {
            operation_id,
            result,
        } => Ok((result, Some(receipt(service, operation_id).await?))),
        Reply::Validated => Ok((
            json!({"dry_run":true,"validated":true,"command":command}),
            None,
        )),
        Reply::Accepted { unit, .. } => {
            let mut receipt = receipt(service, unit.operation_id.clone()).await?;
            receipt.job = Some(unit.operation_id.clone());
            Ok((Value::Null, Some(receipt)))
        }
        _ => Err(error("internal", "unexpected unit admission reply")),
    }
}

async fn unused_native_session(service: &Service, unit: &units::Unit) -> Result<(), ErrorRecord> {
    let session = unit.session_id.clone();
    let adapter = *service
        .units
        .as_ref()
        .and_then(|context| context.read_adapters.get(&unit.spec.runtime))
        .ok_or_else(|| error("runtime_not_installed", "runtime adapter unavailable"))?;
    let config = adapter.config_home(&unit.spec.launch.env);
    let cwd = std::path::PathBuf::from(&unit.spec.cwd);
    let started = unit.started;
    let absent = tokio::task::spawn_blocking(move || {
        adapter.session_uncreated(&config, session.as_deref(), &cwd, started)
    })
    .await
    .map_err(|_| error("internal", "native conversation check failed"))?
    .map_err(unit_error)?;
    if !absent {
        return Err(error(
            "busy",
            "A native conversation may already exist; wait for exact session observation before restarting. Pending input is preserved.",
        ));
    }
    Ok(())
}

async fn phase(
    service: &Service,
    operation: &str,
    from: &str,
    phase: &str,
) -> Result<(), ErrorRecord> {
    units::request(
        &service.writer,
        Request::JobPhase {
            operation: operation.into(),
            from: from.into(),
            phase: phase.into(),
        },
    )
    .await
    .map_err(unit_error)?;
    Ok(())
}

pub async fn run_job(service: &Service, operation: &str) -> Result<Value, ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let _guard = context.gate.lock().await;
    let outcome = execute_job(service, operation).await;
    outcome.map_err(|failure| {
        let mut unknown=error("operation_outcome_unknown",failure.message);
        unknown.details=json!({"operation_id":operation,"inspect":format!("airship operation show {operation}"),"cause":failure.code});
        unknown
    })
}

pub(super) async fn execute_job(service: &Service, operation: &str) -> Result<Value, ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let saved = snapshot(service).await?;
    let mut job = saved
        .jobs
        .iter()
        .find(|job| job.operation == operation)
        .ok_or_else(|| error("internal", "unit job missing"))?
        .clone();
    if job.phase == "finished" {
        let Reply::Complete { result, .. } = units::request(
            &service.writer,
            Request::JobResult {
                operation: operation.into(),
            },
        )
        .await
        .map_err(unit_error)?
        else {
            return Err(error("internal", "operation missing"));
        };
        return Ok(result);
    }
    let mut unit = saved
        .units
        .into_iter()
        .find(|unit| unit.id == job.unit && unit.operation_id == operation)
        .ok_or_else(|| error("busy", "unit job generation changed"))?;
    if job.phase == "accepted" {
        return Err(error("busy", "operation awaits acceptance delivery"));
    }
    if job.phase == "ready" {
        if matches!(job.command.as_str(), "start" | "restart") {
            let runtime = context
                .runtimes
                .get(&job.spec.runtime)
                .or_else(|| {
                    job.spec
                        .runner
                        .as_ref()
                        .and_then(|_| context.runtimes.values().next())
                })
                .ok_or_else(|| error("runtime_not_installed", "runtime adapter is unavailable"))?
                .clone();
            let limits = serde_json::to_value(&job.spec.inputs)
                .map_err(|_| error("internal", "launch inputs serialization failed"))?;
            let runtime = ConfiguredRuntime { runtime, limits };
            let paths = context.launcher.paths.clone();
            let name = unit.name.clone();
            let saved = job.clone();
            tokio::task::spawn_blocking(move || {
                Prepared::build(
                    &paths,
                    &name,
                    &saved.launch,
                    &saved.spec,
                    &runtime,
                    (saved.command == "restart" && saved.spec.runner.is_some())
                        || saved.spec.launch.resume_id.is_some(),
                )
            })
            .await
            .map_err(|failure| error("internal", failure.to_string()))?
            .map_err(unit_error)?;
        }
        if job.command == "restart"
            && super::session_cmds::state(service, &unit.id)
                .await?
                .adoption
                .is_some()
            && job.spec.tags.get("adoption_force").map(String::as_str) != Some("true")
        {
            super::session_cmds::reparent_ready(service, &unit).await?;
        }
        phase(service, operation, "ready", "prepared").await?;
        job.phase = "prepared".into();
    }
    if job.phase == "prepared"
        && (matches!(job.command.as_str(), "stop" | "close")
            || (job.command == "restart" && unit.launch_id != job.launch))
    {
        phase(service, operation, "prepared", "stopping").await?;
        job.phase = "stopping".into();
    }
    if job.phase == "stopping" {
        let launcher = context.launcher.clone();
        let saved = unit.clone();
        let close = job.command == "close";
        tokio::task::spawn_blocking(move || {
            if close && saved.phase == "closed" {
                return Ok(());
            }
            if close {
                launcher.close(&saved)
            } else {
                launcher.stop(&saved)
            }
        })
        .await
        .map_err(|failure| error("internal", failure.to_string()))?
        .map_err(unit_error)?;
        if job.command == "restart" {
            if job.spec.launch.resume_id.is_none()
                && job.spec.runner.is_none()
                && !units::plain::is_plain(&job.spec)
            {
                if !units::conversation::state(&service.writer, &unit.id, &unit.launch_id)
                    .await
                    .map_err(unit_error)?
                    .unused_launch()
                {
                    return Err(error(
                        "busy",
                        "Input or native history appeared before restart; the original conversation and queue are preserved",
                    ));
                }
                unused_native_session(service, &unit).await?;
            }
            units::request(
                &service.writer,
                Request::Replace {
                    unit: unit.id.clone(),
                    operation: operation.into(),
                    launch: job.launch.clone(),
                    permissions: job.spec.permissions.clone(),
                },
            )
            .await
            .map_err(unit_error)?;
            unit.launch_id = job.launch.clone();
            unit.spec = job.spec.clone();
            job.phase = "prepared".into();
        }
    }
    if matches!(job.command.as_str(), "start" | "restart") {
        if job.phase == "prepared" {
            phase(service, operation, "prepared", "dispatching").await?;
            let stored = snapshot(service)
                .await?
                .launches
                .into_iter()
                .find(|launch| launch.id == unit.launch_id)
                .ok_or_else(|| error("internal", "launch missing"))?;
            let prepared = Prepared::restore(&context.launcher.paths, &unit.name, &unit.launch_id)
                .map_err(unit_error)?;
            let launcher = context.launcher.clone();
            let saved = unit.clone();
            tokio::task::spawn_blocking(move || launcher.spawn(&saved, &stored, prepared))
                .await
                .map_err(|failure| error("internal", failure.to_string()))?
                .map_err(unit_error)?;
        } else {
            let launcher = context.launcher.clone();
            tokio::task::spawn_blocking(move || launcher.reconcile())
                .await
                .map_err(|failure| error("internal", failure.to_string()))?
                .map_err(unit_error)?;
        }
    }
    let current = snapshot(service).await?;
    let unit = current
        .units
        .iter()
        .find(|unit| unit.id == job.unit)
        .ok_or_else(|| error("internal", "unit missing"))?;
    if job.command == "restart"
        && unit.phase == "live"
        && unit.launch_id == job.launch
        && let Some(pending) = super::observations::policy::pending(service, &unit.id)
            .await?
            .filter(|pending| {
                pending.armed
                    && pending.spec.model == job.spec.model
                    && pending.spec.effort == job.spec.effort
            })
    {
        airship_engine::observations::request(
            &service.writer,
            airship_engine::observations::Request::Policy(
                airship_engine::observations::policy::Request::Applied {
                    unit: unit.id.clone(),
                    key: pending.key.random,
                    launch: unit.launch_id.clone(),
                },
            ),
        )
        .await
        .map_err(storage_error)?;
    }
    let result = match job.command.as_str() {
        "start" if unit.phase == "live" => units::start_result(unit),
        "restart" if unit.phase == "live" && unit.launch_id == job.launch => {
            json!({"unit":format!("{}:{}",unit.host,unit.name),"session_id":unit.session_id,"resumed":job.spec.launch.resume_id.is_some()})
        }
        "stop" | "close"
            if unit.phase
                == if job.command == "close" {
                    "closed"
                } else {
                    "stopped"
                } =>
        {
            let history = current
                .history
                .iter()
                .find(|row| row.unit_id == unit.id && row.launch_id == unit.launch_id)
                .ok_or_else(|| error("internal", "unit history missing"))?;
            if job.command == "close" {
                json!({"history":history.record})
            } else {
                json!({"unit":format!("{}:{}",unit.host,unit.name),"history_id":history.record["id"]})
            }
        }
        _ => return Err(error("busy", "unit effect remains unconfirmed")),
    };
    units::request(
        &service.writer,
        Request::Complete {
            unit: unit.id.clone(),
            operation: operation.into(),
            command: job.command,
            result: result.clone(),
        },
    )
    .await
    .map_err(unit_error)?;
    Ok(result)
}

fn reconciliation_due(
    last: &mut Option<std::time::Instant>,
    urgent: bool,
    now: std::time::Instant,
) -> bool {
    if !urgent
        && last.is_some_and(|last| now.saturating_duration_since(last) < Duration::from_secs(5))
    {
        return false;
    }
    *last = Some(now);
    true
}

pub async fn reconcile(service: &Service) -> Result<(), ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let guard = context.gate.lock().await;
    let current = shared_snapshot(service).await?;
    let urgent = current.units.iter().any(|unit| {
        unit.closed.is_none()
            && (!matches!(unit.phase.as_str(), "live" | "stopped")
                || unit.spec.runner.is_some()
                || unit.phase == "live" && unit.diagnostic.is_some())
    }) || current
        .jobs
        .iter()
        .any(|job| !["finished", "cancelled"].contains(&job.phase.as_str()));
    {
        let mut last = context
            .reconciled
            .lock()
            .map_err(|_| error("internal", "reconciliation clock unavailable"))?;
        if !reconciliation_due(&mut last, urgent, std::time::Instant::now()) {
            return Ok(());
        }
    }
    if current.jobs.iter().any(|job| job.phase == "accepted") {
        units::request(&service.writer, Request::ExpireAccepted)
            .await
            .map_err(unit_error)?;
    }
    let launcher = context.launcher.clone();
    let audit = context.audit.clone();
    let panes = tokio::task::spawn_blocking(move || {
        let mut audit = audit.lock().map_err(|_| storage::Error::Closed)?;
        let verified = !urgent && audit.verify(&launcher).unwrap_or(false);
        if verified {
            Ok(audit.panes.take())
        } else {
            drop(audit);
            launcher.reconcile()?;
            Ok(None)
        }
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))?
    .map_err(unit_error)?;
    if let Some((checked, panes, revision)) = panes {
        context.observers.audited_panes(
            context.launcher.server.socket().clone(),
            checked,
            panes,
            revision,
        );
    }
    let jobs = shared_snapshot(service).await?;
    for job in jobs
        .jobs
        .iter()
        .filter(|job| !["accepted", "finished", "cancelled"].contains(&job.phase.as_str()))
    {
        let _ = execute_job(service, &job.operation).await;
    }
    drop(guard);
    Ok(())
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
    let spec = spec.clone();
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
mod reconciliation_tests {
    use super::*;

    #[test]
    fn stable_audits_preserve_storage_and_authority_cache_tracks_launch_revocation()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(units::new_launch_id()?);
        std::fs::create_dir(&root)?;
        let outcome = authority_fixture(&root);
        std::fs::remove_dir_all(root)?;
        outcome
    }

    fn authority_fixture(root: &Path) -> Result<(), Box<dyn std::error::Error>> {
        let uid = std::fs::metadata(root)?.uid();
        let paths = Paths::resolve(&root.join("home"), uid)?;
        let writer = Arc::new(Writer::open(
            paths.clone(),
            "fixture".into(),
            Arc::new(SystemClock),
            DecisionLimits::default(),
        )?);
        let roots = Arc::new(RwLock::new(Vec::new()));
        let launcher = Launcher {
            writer: writer.clone(),
            paths,
            roots: roots.clone(),
            server: Client::new(
                "/fixture/tmux".into(),
                Socket::Name("fixture".into()),
                Default::default(),
            )?
            .managed(Hosting::Unregistered),
        };
        let context = Context {
            launcher,
            observers: Default::default(),
            framework: "none".into(),
            gate: Default::default(),
            move_input_gate: Default::default(),
            reconciled: Default::default(),
            audit: Default::default(),
            authority: Default::default(),
            snapshot: Default::default(),
            runtimes: Default::default(),
            read_adapters: Default::default(),
        };
        let (stop, _) = watch::channel(false);
        let service = Service {
            writer,
            home: root.join("home"),
            host: "fixture".into(),
            uid,
            roots,
            units: Some(context),
            generation: String::new(),
            stop,
            ingress: Arc::new(Semaphore::new(1024)),
            jobs: Default::default(),
            tick_gate: Default::default(),
            maintenance: false.into(),
            maintenance_owner: false,
            identity_maintenance: false.into(),
            upgrade_maintenance: false.into(),
            config_retry: false.into(),
            uninstall: Default::default(),
        };
        let runtime =
            crate::client::runtime().map_err(|failure| io::Error::other(failure.message))?;
        runtime.block_on(async {
            let DbReply::UnitsRevision(before) = service.writer.submit(DbRequest::UnitsRevision).await? else { return Err("revision missing".into()); };
            reconcile(&service).await.map_err(|failure| io::Error::other(failure.message))?;
            let DbReply::UnitsRevision(after) = service.writer.submit(DbRequest::UnitsRevision).await? else { return Err("revision missing".into()); };
            assert_eq!(before, after);
            assert!(service.current_roots().await.map_err(|failure| io::Error::other(failure.message))?.is_empty());
            assert!(service.current_roots().await.map_err(|failure| io::Error::other(failure.message))?.is_empty());
            let caller = identity::verify_local(PeerCredentials { uid, gid: uid, pid: Some(42) }, &super::super::status_tests::Inspector(uid), &scope("fixture", uid, &[]))?;
            let authorization = Authorization::for_caller(&caller, false, Some("fixture"))?;
            let generation = service.status().await.map_err(|failure| io::Error::other(failure.message))?.cursor.generation;
            let spec: Spec = serde_json::from_value(json!({
                "role":"fixture","runtime":"stub","cwd":root,"tier":null,"weight":null,
                "model":null,"effort":null,"permissions":"ask","framework":"none","parent":null,"tags":{},"capabilities":[],"oneshot":false,
                "launch":{"unit":"fixture","cwd":root,"unit_dir":root,"mode":"tui","model":null,"effort":null,"permission":"ask",
                    "allow":[],"brief":null,"prompt":null,"session_id":null,"resume_id":null,"skills_dir":null,"extra_dirs":[],"env":{}}
            }))?;
            let Reply::Accepted { unit, .. } = units::request(&service.writer, Request::Begin(Box::new(Begin {
                authorization, generation, key: RequestKey::generate(now())?, command: "start".into(), payload: json!({"name":"fixture"}),
                name: "fixture".into(), spec: Some(Box::new(spec)), launch_id: units::new_launch_id()?, slots: 10, heavy_slots: 10, dry_run: false,
            }))).await? else { return Err("unit missing".into()); };
            units::request(&service.writer, Request::Receipt { launch: unit.launch_id.clone(), pane: "%1".into(), root: storage::LaunchRoot {
                launch_id: unit.launch_id.clone(), unit_id: unit.id.clone(), pid: 42, native_start: "ticks:1".into(), boot_id: "fixture-boot".into(),
                uid, gid: uid, capabilities: None, oneshot: false, read_only: false, created_at: now(),
            }}).await?;
            let live = service.current_roots().await.map_err(|failure| io::Error::other(failure.message))?;
            assert_eq!(live.len(), 1);
            assert_eq!(live[0].launch_id, unit.launch_id);
            assert_eq!(service.current_roots().await.map_err(|failure| io::Error::other(failure.message))?, live);
            units::request(&service.writer, Request::Transition { unit: unit.id.clone(), operation: unit.operation_id.clone(), phase: "launch_unknown".into(), diagnostic: None }).await?;
            let revoked = service.current_roots().await.map_err(|failure| io::Error::other(failure.message))?;
            assert_eq!(revoked.len(), 1);
            assert!(revoked[0].launch_id.is_empty());
            Ok(())
        })
    }

    #[test]
    fn unfinished_work_bypasses_the_stable_audit_interval() {
        let start = std::time::Instant::now();
        let mut last = None;
        assert!(reconciliation_due(&mut last, false, start));
        assert!(!reconciliation_due(
            &mut last,
            false,
            start + Duration::from_millis(250)
        ));
        assert!(reconciliation_due(
            &mut last,
            true,
            start + Duration::from_millis(250)
        ));
        assert!(reconciliation_due(
            &mut last,
            true,
            start + Duration::from_millis(500)
        ));
        assert!(!reconciliation_due(
            &mut last,
            false,
            start + Duration::from_secs(5)
        ));
        assert!(reconciliation_due(
            &mut last,
            false,
            start + Duration::from_millis(5500)
        ));
    }
}

#[cfg(test)]
#[path = "units_start_tests.rs"]
mod start_tests;
