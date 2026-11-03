use super::*;
use airship_engine::{
    framework::{Framework, Loader},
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
        .into_iter()
        .find(|unit| {
            &unit.id == unit_id
                && &unit.launch_id == launch_id
                && unit.closed.is_none()
                && unit.phase == "live"
                && unit.spec.runner.is_some()
                && !engine_units::plain::is_plain(&unit.spec)
        })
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
async fn current(service: &Service, unit: &Unit) -> Result<Option<Step>, ErrorRecord> {
    steps::request(
        &service.writer,
        steps::Request::Current {
            unit: unit.id.clone(),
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
fn active_framework(service: &Service, unit: &Unit) -> Result<Framework, ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let raw = units::raw_config(&service.home)?;
    let mut loader = Loader::new(&service.home);
    loader.native_modes = airship_framework_default::NATIVE_MODES
        .iter()
        .copied()
        .collect();
    loader.bundled = airship_framework_default::RESOURCES
        .iter()
        .map(|resource| (resource.path, resource.bytes))
        .collect();
    loader.setting_overrides = raw["framework_settings"].clone();
    let framework = loader.active(&context.framework, &raw["framework_overrides"]);
    if let Some(failure) = &framework.failure {
        return Err(error(&failure.code, &failure.message));
    }
    if framework.identity != unit.spec.framework {
        return Err(error(
            "framework_invalid",
            "runner framework changed since launch; restart with its configured framework",
        ));
    }
    Ok(framework)
}
fn prompt_file(unit: &Unit, value: &str) -> Result<String, ErrorRecord> {
    let path = Path::new(value);
    let path = if path.is_absolute() {
        path.to_owned()
    } else {
        Path::new(&unit.spec.cwd).join(path)
    };
    let mut body = String::new();
    fs::File::open(path)
        .and_then(|file| file.take(16 * 1024 * 1024 + 1).read_to_string(&mut body))
        .map_err(|failure| error("invalid_value", failure.to_string()))?;
    if body.len() > 16 * 1024 * 1024 {
        return Err(error("content_too_large", "runner prompt exceeds 16 MiB"));
    }
    Ok(body)
}
fn launch_input(
    unit: &Unit,
    framework: &Framework,
    invocation: &Invocation,
    resumed: bool,
) -> Result<airship_engine::runtimes::LaunchSpec, ErrorRecord> {
    let runner = unit
        .spec
        .runner
        .as_ref()
        .ok_or_else(|| error("exec_outside_runner", "unit has no runner"))?;
    let role = runner.specification["role"].as_str().unwrap_or_default();
    let policy = &framework.document["roles"][role]["permissions"]["allow"];
    let allowed = policy["access"].as_str().unwrap_or("read");
    let access = option(invocation, "access").unwrap_or(allowed);
    if !matches!(access, "read" | "write") || access == "write" && allowed != "write" {
        return Err(error("role_refused", "exec access exceeds the runner role"));
    }
    let mut input = unit.spec.launch.clone();
    input.mode = "exec".into();
    input.session_id = None;
    input.resume_id = None;
    input.unit = unit.name.clone();
    input.env.insert("AIRSHIP_ACCESS".into(), access.into());
    input.env.insert("AIRSHIP_UNIT".into(), unit.name.clone());
    input
        .env
        .insert("AIRSHIP_LAUNCH".into(), unit.launch_id.clone());
    input.allow = policy["bash"]
        .as_array()
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    input.extra_dirs = policy["write_dirs"]
        .as_array()
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(|value| {
                    if Path::new(value).is_absolute() {
                        value.into()
                    } else {
                        Path::new(&unit.spec.cwd).join(value).display().to_string()
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    if let Some(value) = option(invocation, "model") {
        input.model = Some(value.into());
    }
    if let Some(value) = option(invocation, "effort") {
        input.effort = Some(value.into());
    }
    if resumed {
        input.prompt = Some(
            if unit
                .spec
                .launch
                .env
                .get("AIRSHIP_MOVE_EXEC_KEY")
                .map(String::as_str)
                == option(invocation, "key")
            {
                unit.spec
                    .launch
                    .env
                    .get("AIRSHIP_MOVE_CONTINUATION")
                    .cloned()
                    .unwrap_or_else(|| "Continue from your last completed step.".into())
            } else {
                "Continue from your last completed step.".into()
            },
        );
        return Ok(input);
    }
    let supplied = if let Some(path) = option(invocation, "prompt_file") {
        prompt_file(unit, path)?
    } else {
        option(invocation, "prompt").unwrap_or_default().into()
    };
    if supplied.len() > 16 * 1024 * 1024 {
        return Err(error("content_too_large", "runner prompt exceeds 16 MiB"));
    }
    if engine_units::answer_forgery(&supplied) {
        return Err(error("answer_forgery", "reserved answer marker"));
    }
    let mut sections=vec!["You are running one headless turn for a framework runner. Complete the requested work within the configured access and command permissions. Return the result to the runner.".to_owned()];
    if let Some(values) = framework.document["brief"]["sections"].as_array() {
        for (index, section) in values.iter().enumerate() {
            if section["for"]
                .as_array()
                .is_some_and(|values| !values.iter().any(|value| value == "lane"))
            {
                continue;
            }
            let text = framework
                .read_text(&format!("/brief/sections/{index}/file"))
                .map_err(|failure| error(&failure.code, failure.message))?;
            if let Some(text) = text {
                sections.push(
                    airship_engine::framework::render(&text, &runner.specification)
                        .map_err(|failure| error(&failure.code, failure.message))?,
                );
            }
        }
    }
    sections.push(supplied);
    input.prompt = Some(sections.join("\n\n"));
    Ok(input)
}
fn durable(path: &Path, bytes: &[u8]) -> Result<(), ErrorRecord> {
    let parent = path
        .parent()
        .ok_or_else(|| error("invalid_value", "output requires a parent directory"))?;
    let temporary = parent.join(format!(
        ".runner-{}",
        engine_units::new_launch_id().map_err(step_error)?
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)
        .map_err(|failure| error("internal", failure.to_string()))?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .and_then(|_| fs::rename(&temporary, path))
        .and_then(|_| fs::File::open(parent)?.sync_all())
        .map_err(|failure| error("internal", failure.to_string()))
}
fn project(
    service: &Service,
    unit: &Unit,
    step: &Step,
    result: &Value,
    last_file: Option<&str>,
) -> Result<(), ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let directory = context.launcher.paths.home().join("units").join(&unit.name);
    let path = directory.join("exec.json");
    let mut saved = match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice::<Value>(&bytes)
            .map_err(|failure| error("internal", failure.to_string()))?,
        Err(failure) if failure.kind() == io::ErrorKind::NotFound => json!({}),
        Err(failure) => return Err(error("internal", failure.to_string())),
    };
    saved[&step.key] = result.clone();
    durable(
        &path,
        &serde_json::to_vec(&saved).map_err(|failure| error("internal", failure.to_string()))?,
    )?;
    if let Some(last_file) = last_file {
        let candidate = if Path::new(last_file).is_absolute() {
            PathBuf::from(last_file)
        } else {
            Path::new(&unit.spec.cwd).join(last_file)
        };
        let parent = candidate
            .parent()
            .ok_or_else(|| error("invalid_value", "invalid last-message path"))?
            .canonicalize()
            .map_err(|failure| error("invalid_value", failure.to_string()))?;
        let workspace = Path::new(&unit.spec.cwd)
            .canonicalize()
            .map_err(|failure| error("invalid_value", failure.to_string()))?;
        if !parent.starts_with(workspace) && !parent.starts_with(&directory) {
            return Err(error(
                "invalid_value",
                "last-message path must stay in the runner workspace or unit directory",
            ));
        }
        let name = candidate
            .file_name()
            .ok_or_else(|| error("invalid_value", "invalid last-message path"))?;
        durable(
            &parent.join(name),
            result["last_message"]
                .as_str()
                .unwrap_or_default()
                .as_bytes(),
        )?;
    }
    Ok(())
}
async fn bind(
    service: &Service,
    caller: &VerifiedCaller,
    unit: &Unit,
    step: &Step,
    session: String,
) -> Result<Step, ErrorRecord> {
    let snapshot = units::snapshot(service).await?;
    let current = snapshot
        .units
        .iter()
        .find(|saved| {
            saved.id == unit.id && saved.launch_id == step.launch_id && saved.phase == "live"
        })
        .ok_or_else(|| error("busy", "runner launch changed"))?;
    if current.session_id.is_none() && current.spec.runtime == step.runtime {
        let root = snapshot
            .launches
            .iter()
            .find(|launch| launch.id == current.launch_id)
            .and_then(|launch| launch.root.as_ref())
            .ok_or_else(|| error("busy", "runner process receipt is missing"))?;
        let path = step
            .execution
            .as_ref()
            .ok_or_else(|| error("busy", "runner output evidence missing"))?
            .directory
            .join("stdout");
        let metadata = fs::metadata(&path).map_err(|failure| error("busy", failure.to_string()))?;
        engine_units::request(
            &service.writer,
            engine_units::Request::BindSession {
                unit: current.id.clone(),
                launch: current.launch_id.clone(),
                revision: current.revision,
                expected: None,
                session: session.clone(),
                runtime: current.spec.runtime.clone(),
                pane: current
                    .pane
                    .clone()
                    .ok_or_else(|| error("busy", "runner pane missing"))?,
                root: root.clone(),
                evidence: engine_units::SessionEvidence::StartingTranscript {
                    path: path.display().to_string(),
                    device: metadata.dev(),
                    inode: metadata.ino(),
                },
            },
        )
        .await
        .map_err(step_error)?;
    }
    if step.session_id == session {
        return Ok(step.clone());
    }
    steps::request(
        &service.writer,
        steps::Request::Bind {
            authorization: authorization(service, caller).await?,
            unit: step.unit_id.clone(),
            launch: step.launch_id.clone(),
            key: step.key.clone(),
            revision: step.revision,
            session,
        },
    )
    .await
    .map_err(step_error)?
    .ok_or_else(|| error("internal", "session binding missing"))
}
async fn stage(
    service: &Service,
    unit: &Unit,
    step: &Step,
    plan: LaunchPlan,
) -> Result<Step, ErrorRecord> {
    let launcher = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?
        .launcher
        .clone();
    let unit = unit.clone();
    let step = step.clone();
    tokio::task::spawn_blocking(move || {
        let staged = step_exec::stage(&launcher, &unit, &step, plan)?;
        step_exec::spawn(&launcher, &unit, &staged)
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))?
    .map_err(step_error)
}
async fn finish_execution(
    service: &Service,
    caller: &VerifiedCaller,
    unit: &Unit,
    step: &Step,
    result: Value,
) -> Result<Value, ErrorRecord> {
    admit(caller, unit, step, RunnerRoute::Finish { key: &step.key })?;
    let launcher = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?
        .launcher
        .clone();
    let saved = unit.clone();
    tokio::task::spawn_blocking(move || step_exec::stop(&launcher, &saved))
        .await
        .map_err(|failure| error("internal", failure.to_string()))?
        .map_err(step_error)?;
    let saved = read(service, unit, &step.key)
        .await?
        .ok_or_else(|| error("internal", "runner step missing"))?;
    transition(service, caller, &saved, "finished", Some(result.clone())).await?;
    Ok(result)
}
async fn exec(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
    unit: &Unit,
) -> Result<Value, ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let key = option(invocation, "key").unwrap_or("agent");
    let saved = read(service, unit, key).await?;
    if let Some(saved) = &saved
        && saved.phase == "finished"
        && !flag(invocation, "again")
    {
        let result = saved
            .result
            .clone()
            .ok_or_else(|| error("internal", "completed runner result missing"))?;
        project(
            service,
            unit,
            saved,
            &result,
            option(invocation, "last_message"),
        )?;
        return Ok(result);
    }
    let runtime_name = option(invocation, "runtime").unwrap_or(&unit.spec.runtime);
    let runtime = context
        .runtimes
        .get(runtime_name)
        .ok_or_else(|| {
            error(
                "runtime_not_installed",
                "headless runtime adapter unavailable",
            )
        })?
        .clone();
    let framework = active_framework(service, unit)?;
    let raw = units::raw_config(&service.home)?;
    let provider = if option(invocation, "provider").is_none()
        && saved.as_ref().is_some_and(|step| step.phase != "finished")
    {
        saved.as_ref().and_then(|step| step.provider.clone())
    } else {
        airship_engine::runtimes::providers::resolve_id(
            &raw,
            &service.host,
            runtime_name,
            &unit.spec.role,
            unit.spec.tier.as_deref(),
            option(invocation, "provider"),
            unit.spec
                .launch
                .provider
                .as_ref()
                .and_then(|value| value["id"].as_str()),
        )
    };
    let resumed = saved.as_ref().is_some_and(|step| {
        step.phase != "finished"
            && (step.phase == "unfinished"
                || step
                    .execution
                    .as_ref()
                    .is_some_and(|execution| execution.dispatching))
    });
    let mut input = launch_input(unit, &framework, invocation, resumed)?;
    input.provider = if let Some(id) = &provider {
        if !airship_engine::runtimes::providers::supports(runtime.read_adapter()) {
            return Err(error(
                "provider_unsupported",
                "runtime does not support custom providers",
            ));
        }
        let config = airship_engine::config::document::Document::load(&service.home)?.resolved(
            Some(&service.host),
            "",
            &service.home,
        )?;
        let selected = airship_engine::runtimes::providers::configured(&config)?
            .remove(id)
            .ok_or_else(|| error("provider_not_found", "provider metadata is not configured"))?;
        if selected.wire_api != "responses" {
            return Err(error(
                "provider_unsupported",
                "runtime requires a Responses API provider",
            ));
        }
        airship_engine::runtimes::providers::ensure_key(&context.launcher.paths, id)
            .map_err(|failure| error(&failure.code, failure.message))?;
        Some(
            serde_json::to_value(selected)
                .map_err(|failure| error("internal", failure.to_string()))?,
        )
    } else {
        None
    };
    let host_mode = raw["hosts"][&service.host]["permissions"]["mode"]
        .as_str()
        .unwrap_or("ask");
    if !units::rank(&input.permission)
        .zip(units::rank(host_mode))
        .is_some_and(|(requested, host)| requested <= host)
    {
        input.permission = host_mode.into();
    }
    let mut step = if let Some(saved) = saved.filter(|saved| saved.phase != "finished") {
        if saved.runtime != runtime_name || saved.provider != provider {
            return Err(error(
                "exec_outside_runner",
                "unfinished step runtime and provider are immutable",
            ));
        }
        saved
    } else {
        let session = runtime
            .allocate_session()
            .map_err(|failure| error(&failure.code, failure.message))?
            .unwrap_or_default();
        begin(
            service,
            caller,
            unit,
            Intent {
                key,
                runtime: runtime_name,
                provider,
                session,
                again: flag(invocation, "again"),
            },
        )
        .await?
    };
    admit(caller, unit, &step, RunnerRoute::Exec { key })?;
    if step.phase == "running"
        && step
            .execution
            .as_ref()
            .is_none_or(|execution| execution.stopped)
    {
        step = transition(service, caller, &step, "unfinished", None).await?;
    }
    let resume_effect = resumed
        && step
            .execution
            .as_ref()
            .is_none_or(|execution| execution.stopped);
    if resume_effect && step.session_id.is_empty() {
        return Err(error(
            "busy",
            "stopped step has pending native session evidence; it cannot launch another session",
        ));
    }
    if step.phase == "intent" || step.phase == "unfinished" {
        step = transition(service, caller, &step, "running", None).await?;
    }
    if step
        .execution
        .as_ref()
        .is_some_and(|execution| execution.stopped)
    {
        input.prompt = Some("Continue from your last completed step.".into());
    }
    input.unit_dir = context
        .launcher
        .paths
        .home()
        .join("units")
        .join(&unit.name)
        .join(&unit.launch_id)
        .display()
        .to_string();
    if !step.session_id.is_empty() {
        input.session_id = Some(step.session_id.clone());
        if resume_effect {
            input.resume_id = Some(step.session_id.clone());
        }
    }
    if step
        .execution
        .as_ref()
        .is_none_or(|execution| execution.stopped)
    {
        let configured = units::ConfiguredRuntime {
            runtime: runtime.clone(),
            limits: serde_json::to_value(&unit.spec.inputs)
                .map_err(|failure| error("internal", failure.to_string()))?,
        };
        let plan = if input.resume_id.is_some() {
            configured.resume(&input)
        } else {
            configured.launch(&input)
        }
        .map_err(|failure| error(&failure.code, failure.message))?;
        stage(service, unit, &step, plan).await?;
    }
    let mut shutdown = service.stop.subscribe();
    loop {
        let saved = read(service, unit, key)
            .await?
            .ok_or_else(|| error("busy", "runner step disappeared"))?;
        if saved.launch_id != unit.launch_id {
            return Err(error("exec_outside_runner", "runner launch changed"));
        }
        step = saved;
        if step.phase == "finished" {
            return step
                .result
                .ok_or_else(|| error("internal", "runner result missing"));
        }
        let execution = step
            .execution
            .as_ref()
            .ok_or_else(|| error("busy", "step spawn is pending reconciliation"))?;
        if execution.stopped {
            return Err(error(
                "not_running",
                "runner step was stopped; restart the runner to resume its session",
            ));
        }
        let (stdout, exit) = step_exec::output(&step).map_err(step_error)?;
        let mut last = String::new();
        let mut denied = Vec::new();
        for line in stdout.lines() {
            if let Some(event) = runtime.parse_exec_line(line) {
                if let Some(session) = event.session_id {
                    if !step.session_id.is_empty() && step.session_id != session {
                        return Err(error(
                            "exec_outside_runner",
                            "runtime reported a different native session",
                        ));
                    }
                    if step.session_id.is_empty() || unit.session_id.is_none() {
                        step = bind(service, caller, unit, &step, session).await?;
                    }
                }
                if event.kind == "denied" {
                    denied.push(event.text.clone());
                }
                if matches!(event.kind.as_str(), "message" | "done" | "error")
                    && !event.text.is_empty()
                {
                    last = event.text;
                }
            }
        }
        if let Some(exit) = exit {
            if step.session_id.is_empty() {
                return Err(error(
                    "busy",
                    "runtime ended before native session evidence; the pending key remains fenced",
                ));
            }
            let result = json!({"key":key,"runtime":step.runtime,"session_id":step.session_id,"exit":exit,"last_message":last,"denied":denied,"resumed":resumed});
            let result = finish_execution(service, caller, unit, &step, result).await?;
            project(
                service,
                unit,
                &step,
                &result,
                option(invocation, "last_message"),
            )?;
            return Ok(result);
        }
        tokio::select! {_=tokio::time::sleep(Duration::from_millis(50))=>{},_=shutdown.changed()=>return Err(error("service_unavailable","service stopped; retry the same runner key to reconcile its native session"))}
    }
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
    if text(invocation, "unit") != unit.name
        && text(invocation, "unit") != format!("{}:{}", unit.host, unit.name)
    {
        return Err(error(
            "exec_outside_runner",
            "finish target must be the caller's own runner",
        ));
    }
    if let Some(saved) = read(service, unit, "_finish").await?
        && saved.phase == "finished"
    {
        if saved.launch_id != unit.launch_id {
            return Err(error(
                "exec_outside_runner",
                "finish belongs to a stale launch",
            ));
        }
        return saved
            .result
            .ok_or_else(|| error("internal", "finish receipt missing"));
    }
    let directory = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?
        .launcher
        .paths
        .home()
        .join("units")
        .join(&unit.name);
    let mut bytes = Vec::new();
    fs::File::open(directory.join("result.json"))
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
    let mut step = match current(service, unit).await? {
        Some(step) => step,
        None => {
            begin(
                service,
                caller,
                unit,
                Intent {
                    key: "_finish",
                    runtime: "runner",
                    provider: None,
                    session: String::new(),
                    again: false,
                },
            )
            .await?
        }
    };
    admit(caller, unit, &step, RunnerRoute::Finish { key: &step.key })?;
    if step.phase == "intent" || step.phase == "unfinished" {
        step = transition(service, caller, &step, "running", None).await?;
    }
    let receipt = json!({"unit":unit.name,"finished":true,"result":result});
    if step.execution.is_some() {
        finish_execution(service, caller, unit, &step, receipt).await
    } else {
        transition(service, caller, &step, "finished", Some(receipt.clone())).await?;
        Ok(receipt)
    }
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}
fn command_plan(unit: &Unit, directory: &Path, argv: &[String]) -> Result<LaunchPlan, ErrorRecord> {
    if argv.is_empty() {
        return Err(error("invalid_value", "empty dependency command"));
    }
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    if !Path::new(&shell).is_absolute() {
        return Err(error(
            "invalid_value",
            "dependency login shell must be absolute",
        ));
    }
    let command = format!(
        "cd {} && exec {}",
        shell_quote(&directory.display().to_string()),
        argv.iter()
            .map(|arg| shell_quote(arg))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let mut env = unit.spec.launch.env.clone();
    env.insert("AIRSHIP_UNIT".into(), unit.name.clone());
    env.insert("AIRSHIP_LAUNCH".into(), unit.launch_id.clone());
    Ok(LaunchPlan {
        argv: vec![shell, "-l".into(), "-c".into(), command],
        env,
        files: BTreeMap::new(),
        stdin: Some("/dev/null".into()),
        session_id: None,
        notes: Vec::new(),
        secret_env: BTreeMap::new(),
    })
}
async fn dependency(
    service: &Service,
    caller: &VerifiedCaller,
    unit: &Unit,
    key: &str,
    directory: &Path,
    argv: &[String],
) -> Result<Value, ErrorRecord> {
    if let Some(saved) = read(service, unit, key).await?
        && saved.phase == "finished"
    {
        return saved
            .result
            .ok_or_else(|| error("internal", "dependency receipt missing"));
    }
    let mut step = begin(
        service,
        caller,
        unit,
        Intent {
            key,
            runtime: "dependency",
            provider: None,
            session: String::new(),
            again: false,
        },
    )
    .await?;
    admit(caller, unit, &step, RunnerRoute::Dependency { key })?;
    if step.phase == "running"
        && step
            .execution
            .as_ref()
            .is_none_or(|execution| execution.stopped)
    {
        step = transition(service, caller, &step, "unfinished", None).await?;
    }
    admit(caller, unit, &step, RunnerRoute::Rehydrate)?;
    if step.phase == "intent" || step.phase == "unfinished" {
        step = transition(service, caller, &step, "running", None).await?;
    }
    if step
        .execution
        .as_ref()
        .is_none_or(|execution| execution.stopped)
    {
        stage(service, unit, &step, command_plan(unit, directory, argv)?).await?;
    }
    let until = tokio::time::Instant::now() + Duration::from_secs(900);
    let mut shutdown = service.stop.subscribe();
    loop {
        step = read(service, unit, key)
            .await?
            .ok_or_else(|| error("busy", "dependency step disappeared"))?;
        if step.launch_id != unit.launch_id {
            return Err(error("exec_outside_runner", "dependency launch changed"));
        }
        if step
            .execution
            .as_ref()
            .is_some_and(|execution| execution.stopped)
        {
            return Err(error("not_running", "dependency step was stopped"));
        }
        let (stdout, exit) = step_exec::output(&step).map_err(step_error)?;
        if exit.is_some() || tokio::time::Instant::now() >= until {
            if stdout.len() > 256 * 1024 {
                return Err(error(
                    "content_too_large",
                    "dependency output exceeds 256 KiB",
                ));
            }
            let result = json!({"key":key,"exit":exit.unwrap_or(124),"last_message":stdout,"timed_out":exit.is_none(),"argv":argv,"dir":directory});
            return finish_execution(service, caller, unit, &step, result).await;
        }
        tokio::select! {_=tokio::time::sleep(Duration::from_millis(50))=>{},_=shutdown.changed()=>return Err(error("service_unavailable","service stopped; retry dependency reconciliation"))}
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Dependency {
    directory: PathBuf,
    argv: Vec<String>,
}
fn detectors(root: &Path, files: &[String]) -> Result<Vec<Dependency>, ErrorRecord> {
    let root = root
        .canonicalize()
        .map_err(|failure| error("invalid_value", failure.to_string()))?;
    let mut chosen = BTreeMap::<PathBuf, (usize, Vec<String>)>::new();
    for name in files {
        let relative = Path::new(name);
        if relative.is_absolute()
            || relative
                .components()
                .any(|component| !matches!(component, std::path::Component::Normal(_)))
        {
            return Err(error(
                "invalid_value",
                "tracked dependency path escapes workspace",
            ));
        }
        let directory = root.join(relative.parent().unwrap_or(Path::new("")));
        let basename = relative
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        if !matches!(
            basename,
            "pnpm-lock.yaml"
                | "package-lock.json"
                | "yarn.lock"
                | "bun.lock"
                | "bun.lockb"
                | "uv.lock"
                | "poetry.lock"
                | "Pipfile.lock"
                | "Gemfile.lock"
                | "composer.lock"
                | "mix.lock"
                | "pubspec.lock"
        ) && !(basename.starts_with("requirements") && basename.ends_with(".txt"))
        {
            continue;
        }
        let real = directory
            .canonicalize()
            .map_err(|failure| error("invalid_value", failure.to_string()))?;
        if !real.starts_with(&root) {
            return Err(error(
                "invalid_value",
                "dependency directory escapes workspace",
            ));
        }
        let (priority, argv): (usize, Vec<&str>) = match basename {
            "pnpm-lock.yaml" => (0, vec!["pnpm", "install", "--frozen-lockfile"]),
            "package-lock.json" => (1, vec!["npm", "ci"]),
            "yarn.lock" => {
                let berry = directory.join(".yarnrc.yml").exists()
                    || fs::read_to_string(directory.join("package.json"))
                        .ok()
                        .and_then(|body| serde_json::from_str::<Value>(&body).ok())
                        .is_some_and(|package| {
                            package["packageManager"].as_str().is_some_and(|value| {
                                value.starts_with("yarn@") && !value.starts_with("yarn@1.")
                            })
                        });
                (
                    2,
                    vec![
                        "yarn",
                        "install",
                        if berry {
                            "--immutable"
                        } else {
                            "--frozen-lockfile"
                        },
                    ],
                )
            }
            "bun.lock" | "bun.lockb" => (3, vec!["bun", "install", "--frozen-lockfile"]),
            "uv.lock" => {
                let workspace =
                    fs::read_to_string(directory.join("pyproject.toml")).is_ok_and(|body| {
                        body.lines()
                            .any(|line| line.trim() == "[tool.uv.workspace]")
                    });
                (
                    4,
                    if workspace {
                        vec!["uv", "sync", "--frozen", "--all-packages"]
                    } else {
                        vec!["uv", "sync", "--frozen"]
                    },
                )
            }
            "poetry.lock" => (5, vec!["poetry", "install", "--no-interaction", "--sync"]),
            "Pipfile.lock" => (6, vec!["pipenv", "sync"]),
            "Gemfile.lock" => (8, vec!["bundle", "install"]),
            "composer.lock" => (9, vec!["composer", "install", "--no-interaction"]),
            "mix.lock" => (10, vec!["mix", "deps.get"]),
            "pubspec.lock" => (
                11,
                vec![
                    if directory.join(".metadata").is_file() {
                        "flutter"
                    } else {
                        "dart"
                    },
                    "pub",
                    "get",
                ],
            ),
            name if name.starts_with("requirements") && name.ends_with(".txt") => {
                (7, vec!["python3", "-m", "venv", ".venv"])
            }
            _ => continue,
        };
        let mut argv = argv.into_iter().map(String::from).collect::<Vec<_>>();
        if priority == 7 {
            let cfg = fs::read_to_string(directory.join(".venv/pyvenv.cfg")).unwrap_or_default();
            let version = cfg
                .lines()
                .find_map(|line| line.strip_prefix("version = "))
                .and_then(|version| {
                    let mut parts = version.split('.');
                    Some(format!("python{}.{}", parts.next()?, parts.next()?))
                })
                .unwrap_or_else(|| "python3".into());
            argv = vec![
                "/bin/sh".into(),
                "-c".into(),
                format!(
                    "{} -m venv .venv && exec .venv/bin/pip install -r {}",
                    shell_quote(&version),
                    shell_quote(basename)
                ),
            ];
        }
        if priority == 7
            && let Some((7, prior)) = chosen.get_mut(&real)
        {
            if let Some(command) = prior.get_mut(2) {
                command.push_str(&format!(" -r {}", shell_quote(basename)));
            }
        } else if chosen.get(&real).is_none_or(|(saved, _)| priority < *saved) {
            chosen.insert(real, (priority, argv));
        }
    }
    Ok(chosen
        .into_iter()
        .map(|(directory, (_, argv))| Dependency { directory, argv })
        .collect())
}
async fn rehydrate_hook(
    service: &Service,
    caller: &VerifiedCaller,
    unit: &Unit,
    framework: &Framework,
    root: &Path,
) -> Result<Value, ErrorRecord> {
    let Some(entry) = framework
        .entry_point("/move/rehydrate/exec")
        .map_err(|failure| error(&failure.code, failure.message))?
    else {
        return Ok(json!({"jobs":[],"replace":false,"notes":[]}));
    };
    let key = "dependency:framework-hook";
    if let Some(saved) = read(service, unit, key).await?
        && saved.phase == "finished"
    {
        return saved
            .result
            .ok_or_else(|| error("internal", "rehydrate hook receipt missing"));
    }
    let mut step = begin(
        service,
        caller,
        unit,
        Intent {
            key,
            runtime: "dependency",
            provider: None,
            session: String::new(),
            again: false,
        },
    )
    .await?;
    admit(caller, unit, &step, RunnerRoute::Rehydrate)?;
    if step.phase != "intent" {
        return Err(error(
            "busy",
            "framework rehydrate delivery is uncertain; inspect its saved job before retrying",
        ));
    }
    step = transition(service, caller, &step, "running", None).await?;
    let raw = units::raw_config(&service.home)?;
    let python = raw["hosts"][&service.host]["frameworks"]["python"]
        .as_str()
        .or_else(|| raw["frameworks"]["python"].as_str())
        .map(PathBuf::from);
    let context = framework::context(&service.home, &service.host, python)?;
    let writer = service.writer.clone();
    let request = json!({"api":1,"hook":"move.rehydrate","core":{"version":airship_protocol::VERSION},"framework":{"name":framework.source,"version":framework.document["version"],"dir":entry.directory},"input":{"root":root,"unit":unit.name},"dry_run":false});
    let scope = identity::CallbackScope {
        framework_label: unit.spec.framework.clone(),
        served: Some(identity::ServedUnit {
            origin_host: None,
            unit_id: unit.id.clone(),
            launch_id: unit.launch_id.clone(),
            parent: unit.spec.parent.clone(),
        }),
    };
    let restrictions = caller.restrictions().clone();
    let cancelled = service.stop.subscribe();
    let timeout = framework.document["move"]["rehydrate"]["timeout_s"]
        .as_u64()
        .unwrap_or(900)
        .clamp(1, 900);
    let job_id = engine_units::new_launch_id().map_err(step_error)?;
    let result = tokio::task::spawn_blocking(move || {
        framework::dispatch(
            &writer,
            &context,
            framework::Hook {
                entry: &entry,
                hook: "move.rehydrate",
                id: "runner-rehydrate",
                job_id,
                request,
                scope,
                restrictions,
                timeout: Duration::from_secs(timeout),
                cancelled,
            },
        )
        .map(framework::Outcome::value)
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))??;
    transition(service, caller, &step, "finished", Some(result.clone())).await?;
    Ok(result)
}
async fn trusted_rehydrate(
    service: &Service,
    caller: &VerifiedCaller,
    unit: &Unit,
    root: &Path,
) -> Result<bool, ErrorRecord> {
    let record = dependency(
        service,
        caller,
        unit,
        "dependency:repo-roots",
        root,
        &[
            "git".into(),
            "rev-list".into(),
            "--max-parents=0".into(),
            "HEAD".into(),
        ],
    )
    .await?;
    if record["exit"] != 0 {
        return Ok(false);
    }
    let mut roots = record["last_message"]
        .as_str()
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect::<Vec<_>>();
    roots.sort();
    roots.truncate(3);
    if roots.is_empty()
        || roots.iter().any(|root| {
            ![40, 64].contains(&root.len()) || !root.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
    {
        return Ok(false);
    }
    let identity = json!({"roots":roots,"root":root,"name":root.file_name().map(|name|name.to_string_lossy()),"remotes":{}});
    let DbReply::Repos(saved) = service
        .writer
        .submit(DbRequest::Repos(airship_engine::repos::Request::List))
        .await
        .map_err(step_error)?
    else {
        return Err(error("internal", "repository trust records unavailable"));
    };
    Ok(saved["repos"].as_array().is_some_and(|rows| {
        rows.iter().any(|row| {
            row["path"] == json!(root) && row["identity"] == identity && row["trusted"] == true
        })
    }))
}
async fn repository_dependencies(
    service: &Service,
    caller: &VerifiedCaller,
    unit: &Unit,
    root: &Path,
    notes: &mut Vec<String>,
) -> Result<Option<Vec<Dependency>>, ErrorRecord> {
    if !root.join(".airship/move.json").exists() && !root.join(".airship/rehydrate").exists() {
        return Ok(None);
    }
    let base = dependency(
        service,
        caller,
        unit,
        "dependency:repo-base",
        root,
        &[
            "/bin/sh".into(),
            "-c".into(),
            "git merge-base HEAD '@{upstream}' 2>/dev/null || git rev-parse HEAD".into(),
        ],
    )
    .await?;
    let base = base["last_message"].as_str().unwrap_or_default().trim();
    if ![40, 64].contains(&base.len()) || !base.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        notes.push("Repository dependency configuration has no verified committed base".into());
        return Ok(None);
    }
    let configuration = dependency(
        service,
        caller,
        unit,
        "dependency:repo-config",
        root,
        &[
            "git".into(),
            "show".into(),
            format!("{base}:.airship/move.json"),
        ],
    )
    .await?;
    if configuration["exit"] == 0 {
        let value: Value =
            serde_json::from_str(configuration["last_message"].as_str().unwrap_or_default())
                .map_err(|failure| error("invalid_value", failure.to_string()))?;
        if let Some(jobs) = value["rehydrate"].as_array() {
            if !trusted_rehydrate(service, caller, unit, root).await? {
                notes.push(format!(
                    "Repository dependency commands skipped: airship repo trust {}",
                    root.display()
                ));
                return Ok(None);
            }
            let values = Value::Array(
                jobs.iter()
                    .map(|argv| json!({"dir":".","argv":argv}))
                    .collect(),
            );
            return extra_dependencies(root, &values).map(Some);
        }
    }
    if !root.join(".airship/rehydrate").exists() {
        return Ok(None);
    }
    if !trusted_rehydrate(service, caller, unit, root).await? {
        notes.push(format!(
            "Repository rehydrate executable skipped: airship repo trust {}",
            root.display()
        ));
        return Ok(None);
    }
    let source = dependency(
        service,
        caller,
        unit,
        "dependency:repo-script",
        root,
        &[
            "git".into(),
            "show".into(),
            format!("{base}:.airship/rehydrate"),
        ],
    )
    .await?;
    let mode = dependency(
        service,
        caller,
        unit,
        "dependency:repo-script-mode",
        root,
        &[
            "git".into(),
            "ls-tree".into(),
            base.into(),
            "--".into(),
            ".airship/rehydrate".into(),
        ],
    )
    .await?;
    if source["exit"] != 0
        || mode["exit"] != 0
        || !mode["last_message"]
            .as_str()
            .unwrap_or_default()
            .starts_with("100755 ")
    {
        notes.push(
            "Repository rehydrate executable is absent or not executable at the committed base"
                .into(),
        );
        return Ok(None);
    }
    let launcher = &service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?
        .launcher;
    let path = launcher
        .paths
        .home()
        .join("units")
        .join(&unit.name)
        .join(&unit.launch_id)
        .join("repository-rehydrate");
    durable(
        &path,
        source["last_message"]
            .as_str()
            .unwrap_or_default()
            .as_bytes(),
    )?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
        .map_err(|failure| error("internal", failure.to_string()))?;
    Ok(Some(vec![Dependency {
        directory: root.into(),
        argv: vec![path.display().to_string()],
    }]))
}
fn extra_dependencies(root: &Path, values: &Value) -> Result<Vec<Dependency>, ErrorRecord> {
    let mut jobs = Vec::new();
    if let Some(values) = values.as_array() {
        for job in values {
            let relative = Path::new(job["dir"].as_str().unwrap_or("."));
            if relative.is_absolute()
                || relative
                    .components()
                    .any(|component| matches!(component, std::path::Component::ParentDir))
            {
                return Err(error(
                    "framework_invalid",
                    "dependency job escapes workspace",
                ));
            }
            let directory = root
                .join(relative)
                .canonicalize()
                .map_err(|failure| error("invalid_value", failure.to_string()))?;
            if !directory.starts_with(root) {
                return Err(error(
                    "framework_invalid",
                    "dependency job escapes workspace",
                ));
            }
            let argv = job["argv"]
                .as_array()
                .ok_or_else(|| error("framework_invalid", "dependency job requires argv"))?
                .iter()
                .map(|value| {
                    value.as_str().map(String::from).ok_or_else(|| {
                        error("framework_invalid", "dependency argv must be strings")
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            if argv.is_empty() || argv.len() > 256 || argv.iter().any(|value| value.len() > 65536) {
                return Err(error("framework_invalid", "invalid dependency argv bounds"));
            }
            jobs.push(Dependency { directory, argv });
        }
    }
    Ok(jobs)
}
async fn rehydrate(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
    unit: &Unit,
) -> Result<Value, ErrorRecord> {
    let requested = Path::new(text(invocation, "dir"));
    let requested = if requested.is_absolute() {
        requested.to_owned()
    } else {
        Path::new(&unit.spec.cwd).join(requested)
    };
    let root = requested
        .canonicalize()
        .map_err(|failure| error("invalid_value", failure.to_string()))?;
    let cwd = Path::new(&unit.spec.cwd)
        .canonicalize()
        .map_err(|failure| error("invalid_value", failure.to_string()))?;
    if root != cwd {
        return Err(error(
            "exec_outside_runner",
            "rehydrate must target the runner's own workspace",
        ));
    }
    let tracking = dependency(
        service,
        caller,
        unit,
        "dependency:tracked",
        &root,
        &["git".into(), "ls-files".into(), "-z".into()],
    )
    .await?;
    let mut jobs = Vec::new();
    let mut notes = Vec::new();
    if tracking["exit"] != 0 {
        return Ok(json!({"jobs":[],"notes":["tracked dependency discovery failed"],"ok":false}));
    }
    let files = tracking["last_message"]
        .as_str()
        .unwrap_or_default()
        .split('\0')
        .filter(|value| !value.is_empty())
        .map(String::from)
        .collect::<Vec<_>>();
    let mut detected = detectors(&root, &files)?;
    let framework = active_framework(service, unit)?;
    let settings = &framework.document["move"]["rehydrate"];
    if let Some(repository) =
        repository_dependencies(service, caller, unit, &root, &mut notes).await?
    {
        detected = repository;
    } else {
        if settings["mode"] == "off" {
            return Ok(json!({"jobs":[],"notes":notes,"ok":true}));
        }
        if settings["mode"] == "replace" {
            detected.clear();
        }
        detected.extend(extra_dependencies(&root, &settings["jobs"])?);
        let hook = rehydrate_hook(service, caller, unit, &framework, &root).await?;
        if hook["replace"] == true {
            detected.clear();
        }
        detected.extend(extra_dependencies(&root, &hook["jobs"])?);
        if let Some(values) = hook["notes"].as_array() {
            notes.extend(values.iter().filter_map(Value::as_str).map(String::from));
        }
    }
    if root.join("mise.toml").exists() || root.join(".tool-versions").exists() {
        let argv=vec!["/bin/sh".into(),"-c".into(),"if command -v mise >/dev/null 2>&1; then exec mise install; elif command -v asdf >/dev/null 2>&1; then exec asdf install; fi".into()];
        let result =
            dependency(service, caller, unit, "dependency:toolchain", &root, &argv).await?;
        jobs.push(json!({"id":"dependency:toolchain","cmd":argv,"dir":root,"ok":result["exit"]==0,"last_line":result["last_message"].as_str().unwrap_or_default().lines().last().unwrap_or_default()}));
    }
    if !detected.is_empty() {
        let launcher = &service
            .units
            .as_ref()
            .ok_or_else(|| error("internal", "unit context unavailable"))?
            .launcher;
        let directory = launcher
            .paths
            .home()
            .join("units")
            .join(&unit.name)
            .join("dependency-jobs");
        match fs::DirBuilder::new().mode(0o700).create(&directory) {
            Ok(()) => {}
            Err(failure) if failure.kind() == io::ErrorKind::AlreadyExists => {}
            Err(failure) => return Err(error("internal", failure.to_string())),
        }
        let metadata = fs::symlink_metadata(&directory)
            .map_err(|failure| error("internal", failure.to_string()))?;
        if !metadata.is_dir()
            || metadata.file_type().is_symlink()
            || metadata.uid() != service.uid
            || metadata.mode() & 0o077 != 0
        {
            return Err(error(
                "invalid_value",
                "dependency artifacts must be an owned private directory",
            ));
        }
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
        if !Path::new(&shell).is_absolute() {
            return Err(error(
                "invalid_value",
                "dependency login shell must be absolute",
            ));
        }
        let mut script = String::from("umask 077\n");
        for (index, job) in detected.iter().enumerate() {
            let command = job
                .argv
                .iter()
                .map(|arg| shell_quote(arg))
                .collect::<Vec<_>>()
                .join(" ");
            let command = if matches!(job.argv.first().map(String::as_str), Some("pnpm" | "yarn")) {
                format!(
                    "if command -v {} >/dev/null 2>&1; then exec {}; else exec corepack {}; fi",
                    shell_quote(&job.argv[0]),
                    command,
                    command
                )
            } else {
                format!("exec {command}")
            };
            let path = directory.join(index.to_string());
            let exit = shell_quote(&path.with_extension("exit").display().to_string());
            let temporary = shell_quote(&path.with_extension("pending").display().to_string());
            script.push_str(&format!("if [ ! -f {exit} ]; then (cd {} && {} -l -c {}) > {} 2>&1; code=$?; printf '%s\\n' \"$code\" > {temporary}; /bin/mv {temporary} {exit}; fi &\n",shell_quote(&job.directory.display().to_string()),shell_quote(&shell),shell_quote(&command),shell_quote(&path.with_extension("output").display().to_string())));
            if index % 2 == 1 {
                script.push_str("wait\n");
            }
        }
        script.push_str("wait\n");
        let batch = dependency(
            service,
            caller,
            unit,
            "dependency:jobs",
            &root,
            &["/bin/bash".into(), "-c".into(), script],
        )
        .await?;
        for (index, job) in detected.iter().enumerate() {
            let path = directory.join(index.to_string());
            let exit = fs::read_to_string(path.with_extension("exit"))
                .ok()
                .and_then(|value| value.trim().parse::<i32>().ok());
            let mut output = Vec::new();
            if let Ok(mut file) = fs::File::open(path.with_extension("output")) {
                let length = file
                    .metadata()
                    .map_err(|failure| error("internal", failure.to_string()))?
                    .len();
                file.seek(SeekFrom::Start(length.saturating_sub(65536)))
                    .and_then(|_| file.take(65536).read_to_end(&mut output))
                    .map_err(|failure| error("internal", failure.to_string()))?;
            }
            let text = String::from_utf8_lossy(&output);
            jobs.push(json!({"id":format!("dependency:{index}"),"cmd":job.argv,"dir":job.directory,"ok":exit==Some(0),"exit":exit.unwrap_or(124),"last_line":text.lines().last().unwrap_or_default()}));
        }
        if batch["timed_out"] == true {
            notes.push("Dependency batch reached its bounded execution deadline".into());
        }
    }

    Ok(json!({"ok":jobs.iter().all(|job|job["ok"]==true),"jobs":jobs,"notes":notes}))
}
async fn provider(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
    unit: &Unit,
) -> Result<Value, ErrorRecord> {
    let key = option(invocation, "key").ok_or_else(|| {
        error(
            "exec_outside_runner",
            "provider execution requires its saved unfinished step key",
        )
    })?;
    let step = read(service, unit, key)
        .await?
        .ok_or_else(|| error("exec_outside_runner", "provider step is not recorded"))?;
    let id = option(invocation, "id").unwrap_or_default();
    admit(
        caller,
        unit,
        &step,
        RunnerRoute::ProviderStep { key, provider: id },
    )?;
    Ok(json!({"accepted":true}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dependency_detection_keeps_frozen_precedence_and_workspace_scope()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "airship-dependency-{}",
            engine_units::new_launch_id()?
        ));
        fs::create_dir(&root)?;
        let result = (|| {
            fs::create_dir(root.join("web"))?;
            fs::create_dir(root.join("api"))?;
            fs::write(
                root.join("api/pyproject.toml"),
                "[tool.uv.workspace]\nmembers=[]\n",
            )?;
            let files = [
                "web/package-lock.json",
                "web/pnpm-lock.yaml",
                "api/uv.lock",
                "Cargo.lock",
            ]
            .map(String::from);
            let jobs =
                detectors(&root, &files).map_err(|failure| io::Error::other(failure.message))?;
            assert_eq!(jobs.len(), 2);
            assert!(
                jobs.iter()
                    .any(|job| job.argv == ["pnpm", "install", "--frozen-lockfile"])
            );
            assert!(
                jobs.iter()
                    .any(|job| job.argv == ["uv", "sync", "--frozen", "--all-packages"])
            );
            assert!(detectors(&root, &["../outside/package-lock.json".into()]).is_err());
            std::os::unix::fs::symlink(std::env::temp_dir(), root.join("outside"))?;
            assert!(detectors(&root, &["outside/package-lock.json".into()]).is_err());
            Ok::<_, Box<dyn std::error::Error>>(())
        })();
        fs::remove_dir_all(root)?;
        result
    }
    #[test]
    fn shell_arguments_keep_reserved_characters_literal() {
        assert_eq!(shell_quote("plain"), "'plain'");
        assert_eq!(shell_quote("a'$(command)"), "'a'\"'\"'$(command)'");
    }
}
