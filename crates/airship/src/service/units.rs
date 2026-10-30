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
    pub launcher: Launcher,
    pub framework: String,
    pub gate: tokio::sync::Mutex<()>,
    pub runtimes: BTreeMap<String, Arc<dyn Runtime + Send + Sync>>,
}
fn unit_error(failure: storage::Error) -> ErrorRecord {
    match failure {
        storage::Error::InvalidRequest("unit_exists") => {
            error("already_exists", "unit name is already in use")
        }
        storage::Error::InvalidRequest("no_capacity") => {
            error("no_capacity", "host has no available reservation")
        }
        storage::Error::NotFound => error("unit_not_found", "unit was not found"),
        storage::Error::RevisionChanged => error(
            "busy",
            "unit lifecycle evidence is incomplete; inspect the unit before retrying",
        ),
        failure => storage_error(failure),
    }
}
fn raw_config(home: &Path) -> Result<Value, ErrorRecord> {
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
fn executable(name: &str) -> PathBuf {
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
    let server = Client::new(executable("tmux"), socket, environment)
        .map_err(|failure| error("config_invalid", failure.to_string()))?
        .managed(Hosting::Unregistered);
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
    let runtimes: BTreeMap<String, Arc<dyn Runtime + Send + Sync>> = BTreeMap::from([(
        "claude".into(),
        Arc::new(adapter) as Arc<dyn Runtime + Send + Sync>,
    )]);
    Ok(Context {
        launcher: Launcher {
            writer,
            paths,
            server,
            roots,
        },
        framework,
        gate: tokio::sync::Mutex::new(()),
        runtimes,
    })
}
async fn snapshot(service: &Service) -> Result<Snapshot, ErrorRecord> {
    match units::request(&service.writer, Request::Read)
        .await
        .map_err(unit_error)?
    {
        Reply::Snapshot(snapshot) => Ok(snapshot),
        _ => Err(error("internal", "unexpected unit snapshot")),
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
fn rank(mode: &str) -> Option<u8> {
    match mode {
        "ask" => Some(0),
        "auto" => Some(1),
        "unattended" => Some(2),
        _ => None,
    }
}
fn resolve(
    home: &Path,
    active_framework: &str,
    runtimes: &BTreeMap<String, Arc<dyn Runtime + Send + Sync>>,
    host: &str,
    parent: Option<String>,
    invocation: &Invocation,
) -> Result<Spec, ErrorRecord> {
    if option(invocation, "provider").is_some() {
        return Err(error(
            "provider_unsupported",
            "Configured providers are not supported by this service.",
        ));
    }
    for unsupported in ["worktree", "allow_shared_worktree"] {
        if flag(invocation, unsupported) {
            return Err(error(
                "invalid_value",
                "This service cannot provision a worktree.",
            ));
        }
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
    let framework = loader.active(active_framework, &raw["framework_overrides"]);
    if let Some(failure) = framework.failure {
        return Err(error(&failure.code, failure.message));
    }
    let requested = text(invocation, "role");
    let role = framework.roles.get(requested);
    if role.is_none() && !["agent", "lane", "orchestrator"].contains(&requested) {
        return Err(error("role_not_found", "unknown framework role"));
    }
    let kind = role.map(|role| role.kind.as_str()).unwrap_or(requested);
    if role.is_some_and(|role| role.run.is_some() || role.kind == "lane") {
        return Err(error(
            "role_refused",
            "runner roles must use the lane command",
        ));
    }
    if role.is_some_and(|role| role.resolve.is_some()) {
        return Err(error(
            "framework_hook_failed",
            "The service cannot safely run this role's resolver.",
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
        .or_else(|| runtimes.keys().next().cloned())
        .ok_or_else(|| error("runtime_not_installed", "runtime is unavailable"))?;
    if !runtimes.contains_key(&runtime) {
        return Err(error(
            "runtime_not_installed",
            "runtime adapter is unavailable",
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
    let choose = |field: &str| {
        option(invocation, field)
            .or_else(|| {
                tier.as_ref().and_then(|tier| {
                    host_config["tiers"][tier][&runtime][field]
                        .as_str()
                        .map(String::from)
                })
            })
            .or_else(|| {
                tier.as_ref().and_then(|tier| {
                    raw["tiers"][tier][&runtime][field]
                        .as_str()
                        .map(String::from)
                })
            })
            .or_else(|| {
                resolved_tier.and_then(|tier| {
                    if field == "model" {
                        tier.model
                            .get(&runtime)
                            .or_else(|| tier.model.get("*"))
                            .cloned()
                    } else {
                        tier.effort
                            .get(&runtime)
                            .or_else(|| tier.effort.get("*"))
                            .cloned()
                    }
                })
            })
            .or_else(|| {
                host_config["models"][&runtime][kind][field]
                    .as_str()
                    .map(String::from)
            })
            .or_else(|| {
                raw["models"][&runtime][kind][field]
                    .as_str()
                    .map(String::from)
            })
            .or_else(|| {
                host_config["models"][&runtime]["default"][field]
                    .as_str()
                    .map(String::from)
            })
            .or_else(|| {
                raw["models"][&runtime]["default"][field]
                    .as_str()
                    .map(String::from)
            })
    };
    let model = choose("model");
    let effort = choose("effort");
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
    let cwd = option(invocation, "cwd").map(PathBuf::from).unwrap_or(
        std::env::current_dir().map_err(|failure| error("invalid_value", failure.to_string()))?,
    );
    let cwd = cwd
        .canonicalize()
        .map_err(|failure| error("invalid_value", failure.to_string()))?;
    if !cwd.is_dir() {
        return Err(error("invalid_value", "cwd is not a directory"));
    }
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
    if let Some(values) = invocation.arguments.get("cap").and_then(Value::as_array) {
        for value in values
            .iter()
            .filter_map(Value::as_str)
            .flat_map(|value| value.split(','))
        {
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
    Ok(Spec {
        socket: String::new(),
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
        framework: framework.identity,
        parent,
        tags,
        capabilities,
        oneshot: kind == "lane",
        launch: LaunchSpec {
            unit: String::new(),
            cwd: cwd.display().to_string(),
            unit_dir: String::new(),
            mode: "tui".into(),
            model,
            provider: None,
            effort,
            permission: permissions,
            allow: Vec::new(),
            brief: None,
            prompt,
            session_id: Some(session_id),
            resume_id: option(invocation, "resume"),
            skills_dir: None,
            extra_dirs: Vec::new(),
            env: environment,
        },
    })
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
        CommandId::Start | CommandId::Stop | CommandId::Restart | CommandId::Close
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
                json!({"units":active.into_iter().filter(|unit|{let role=text(invocation,"role");(role.is_empty()||unit.spec.role==role)&&(!flag(invocation,"dead")||unit.phase=="stopped")}).map(units::public_unit).collect::<Vec<_>>(),"other":[]})
            }
            CommandId::Show => {
                let name = target(service, text(invocation, "target"))?;
                let unit = active
                    .into_iter()
                    .find(|unit| unit.name == name)
                    .ok_or_else(|| error("unit_not_found", "unit was not found"))?;
                let dir = context.launcher.paths.home().join("units").join(name);
                let mut spec = serde_json::to_value(&unit.spec.launch)
                    .map_err(|failure| error("internal", failure.to_string()))?;
                spec["role"] = json!(unit.spec.role);
                spec["runtime"] = json!(unit.spec.runtime);
                spec["tags"] = json!(unit.spec.tags);
                spec["owns_worktree"] = json!(false);
                spec["branch"] = Value::Null;
                spec["ctx_limit_source"] = Value::Null;
                let status = service.status().await?;
                let decisions:Vec<_>=status.decisions.iter().filter(|decision|matches!(&decision.input.asker,Asker::Unit {unit:asker} if asker==&unit.id || asker==&unit.name)).map(public_decision).collect();
                json!({"unit":units::public_unit(unit),"exit":null,"finished":null,"spec":spec,"decisions":decisions,"exec":{},"result":null,"paths":{"unit_dir":dir,"state":context.launcher.paths.database(),"handoff":dir.join("handoff.md"),"log":dir.join("log")},"history":snapshot.history.iter().filter(|row|row.record["name"]==name).take(5).map(|row|&row.record).collect::<Vec<_>>()})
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
    let _guard = context.gate.lock().await;
    let key = key.ok_or_else(|| error("bad_args", "mutation requires request key"))?;
    let key = RequestKey {
        random: key.random,
        issued_at: key.issued_at,
    };
    let command = match invocation.command {
        CommandId::Start => "start",
        CommandId::Stop => "stop",
        CommandId::Restart => "restart",
        CommandId::Close => "close",
        _ => return Err(error("bad_args", "unknown unit mutation")),
    };
    if command == "restart"
        && (flag(invocation, "fresh") || option(invocation, "message").is_some())
    {
        return Err(error(
            "invalid_value",
            "Restart with --fresh or --message is unavailable; omit these flags.",
        ));
    }
    let mut spec = if command == "start" {
        let home = context.launcher.paths.home().to_owned();
        let framework = context.framework.clone();
        let runtimes = context.runtimes.clone();
        let host = service.host.clone();
        let invocation = invocation.clone();
        let parent = match caller.principal() {
            Principal::Unit { unit_id, .. } => Some(unit_id.clone()),
            _ => None,
        };
        Some(
            tokio::task::spawn_blocking(move || {
                resolve(&home, &framework, &runtimes, &host, parent, &invocation)
            })
            .await
            .map_err(|failure| error("internal", failure.to_string()))??,
        )
    } else {
        None
    };
    let name = if command == "start" {
        option(invocation, "name").unwrap_or_else(|| {
            format!(
                "{}-{}",
                spec.as_ref()
                    .map(|spec| spec.role.as_str())
                    .unwrap_or("unit"),
                key.random.get(..8).unwrap_or("invalid")
            )
        })
    } else {
        target(service, text(invocation, "target"))?.into()
    };
    if !units::valid_name(&name) {
        return Err(error("invalid_value", "invalid unit name"));
    }
    if let Some(spec) = &mut spec {
        spec.socket = match context.launcher.server.socket() {
            Socket::Name(name) => name.clone(),
            Socket::Path(path) => path.display().to_string(),
        };
        spec.launch.unit = name.clone();
        spec.launch.env.insert("AIRSHIP_UNIT".into(), name.clone());
    }
    let launch = launch_id()?;
    if let Some(spec) = &mut spec {
        let runtime = context
            .runtimes
            .get(&spec.runtime)
            .ok_or_else(|| error("runtime_not_installed", "runtime adapter is unavailable"))?;
        let session_id = Prepared::validate(
            &context.launcher.paths,
            &name,
            &launch,
            spec,
            runtime.as_ref(),
            spec.launch.resume_id.is_some(),
        )
        .map_err(|failure| error(&failure.code, failure.message))?;
        spec.launch.session_id = session_id;
    }

    let raw = raw_config(context.launcher.paths.home())?;
    let host = &raw["hosts"][&service.host];
    let dry_run = invocation.options.get("dry_run") == Some(&Value::Bool(true));
    caller
        .revalidate(
            &NativeProcessInspector,
            &scope(
                &service.host,
                service.uid,
                &context
                    .launcher
                    .roots
                    .read()
                    .map_err(|_| error("internal", "launch roots unavailable"))?,
            ),
        )
        .map_err(|failure| error(failure.code(), failure.to_string()))?;
    let authorization = Authorization::for_caller(caller, false, None).map_err(unit_error)?;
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
    let (mut unit, mut stored_launch) = match accepted {
        Reply::Complete {
            operation_id,
            result,
        } => return Ok((result, Some(receipt(service, operation_id).await?))),
        Reply::Validated => {
            return Ok((
                json!({"dry_run":true,"validated":true,"command":command}),
                None,
            ));
        }
        Reply::Accepted {
            unit,
            launch,
            replay,
        } => {
            if replay {
                let mut record = error(
                    "operation_outcome_unknown",
                    "inspect the accepted unit operation; no spawn was retried",
                );
                record.details = json!({"operation_id":unit.operation_id,"inspect":format!("airship operation show {}",unit.operation_id)});
                return Err(record);
            }
            (*unit, *launch)
        }
        _ => return Err(error("internal", "unexpected unit admission reply")),
    };
    let operation_id = unit.operation_id.clone();
    let outcome = async {
    let result = if command == "start" || command == "restart" {
        if command=="restart" {
            unit.spec.launch.prompt=None;
            let host_mode=host["permissions"]["mode"].as_str().unwrap_or("ask");
            let requested=unit.spec.permission_override.as_deref().unwrap_or(host_mode);
            let mode=if rank(requested).zip(rank(host_mode)).is_some_and(|(unit,host)|unit<=host) {requested}else{host_mode};
            unit.spec.permissions=mode.into();unit.spec.launch.permission=mode.into();
        }
        let runtime = context
            .runtimes
            .get(&unit.spec.runtime)
            .ok_or_else(|| error("runtime_not_installed", "runtime adapter is unavailable"))?
            .clone();
        let paths = context.launcher.paths.clone();
        let saved = unit.clone();
        let id = if command == "restart" {
            launch.clone()
        } else {
            unit.launch_id.clone()
        };
        let resume = command == "restart" || unit.spec.launch.resume_id.is_some();
        let prepared = tokio::task::spawn_blocking(move || {
            Prepared::build(
                &paths,
                &saved.name,
                &id,
                &saved.spec,
                runtime.as_ref(),
                resume,
            )
        })
        .await
        .map_err(|failure| error("internal", failure.to_string()))?
        .map_err(unit_error)?;
        if command == "restart" {
            let launcher = context.launcher.clone();
            let saved = unit.clone();
            tokio::task::spawn_blocking(move || launcher.stop(&saved))
                .await
                .map_err(|failure| error("internal", failure.to_string()))?
                .map_err(unit_error)?;
            units::request(
                &service.writer,
                Request::Replace {
                    unit: unit.id.clone(),
                    operation: unit.operation_id.clone(),
                    launch: launch.clone(),
                    permissions:unit.spec.permissions.clone(),
                },
            )
            .await
            .map_err(unit_error)?;
            unit.launch_id = launch;
            stored_launch = airship_engine::units::Launch {
                id: unit.launch_id.clone(),
                operation_id: unit.operation_id.clone(),
                unit_id: unit.id.clone(),
                previous: Some(stored_launch.id),
                phase: "intent".into(),
                client: None,
                root: None,
            };
        }
        let launcher = context.launcher.clone();
        let saved = unit.clone();
        tokio::task::spawn_blocking(move || launcher.spawn(&saved, &stored_launch, prepared))
            .await
            .map_err(|failure| error("internal", failure.to_string()))?
            .map_err(unit_error)?;
        if command=="start" {
            let current=snapshot(service).await?.units.into_iter().find(|saved|saved.id==unit.id).ok_or_else(||error("internal","started unit missing"))?;
            units::start_result(&current)
        } else {json!({"unit":format!("{}:{}",unit.host,unit.name),"session_id":unit.spec.launch.session_id,"resumed":resume})}
    } else {
        let launcher = context.launcher.clone();
        let saved = unit.clone();
        let close = command == "close";
        tokio::task::spawn_blocking(move || {
            if close {
                launcher.close(&saved)
            } else {
                launcher.stop(&saved)
            }
        })
        .await
        .map_err(|failure| error("internal", failure.to_string()))?
        .map_err(unit_error)?;
        let snapshot = snapshot(service).await?;
        let history = snapshot
            .history
            .iter()
            .find(|record| record.unit_id == unit.id && record.launch_id == unit.launch_id)
            .map(|history|history.record.clone())
            .ok_or_else(|| error("internal", "unit history missing"))?;
        if close {
            json!({"history":history})
        } else {
            json!({"unit":format!("{}:{}",unit.host,unit.name),"history_id":history["id"]})
        }
    };
    units::request(
        &service.writer,
        Request::Complete {
            unit: unit.id,
            operation: unit.operation_id.clone(),
            command: command.into(),
            result: result.clone(),
        },
    )
    .await
    .map_err(unit_error)?;
    Ok((result, Some(receipt(service, unit.operation_id).await?)))
    }.await;
    outcome.map_err(|failure: ErrorRecord| {
        let mut unknown=error("operation_outcome_unknown",failure.message);
        unknown.details=json!({"operation_id":operation_id,"inspect":format!("airship operation show {operation_id}"),"cause":failure.code});
        unknown
    })
}

async fn receipt(service: &Service, id: String) -> Result<Receipt, ErrorRecord> {
    let status = service.status().await?;
    Ok(Receipt {
        operation: OperationId::try_from(id)
            .map_err(|failure| error("internal", failure.to_string()))?,
        cursor: cursor(status.cursor),
        shutdown: false,
    })
}
