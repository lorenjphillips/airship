use super::*;
use airship_engine::runtimes::{ExecStream, RunnerLaunch};

const HEADLESS: &str = "You are running one headless turn for a framework runner. Complete the requested work within the configured access and command permissions. Return the result to the runner.";
const DENIED_BYTES: usize = 256 * 1024;
const DENIED_TRUNCATED: &str = "More denied actions were not recorded.";
const POLL_CEILING: Duration = Duration::from_secs(1);
const QUIET_CEILING: Duration = Duration::from_secs(2 * 60 * 60);

pub(super) struct Quiet {
    written: u64,
    since: tokio::time::Instant,
}
impl Quiet {
    pub(super) fn new(now: tokio::time::Instant) -> Self {
        Self {
            written: 0,
            since: now,
        }
    }
    pub(super) fn expired(&mut self, written: u64, now: tokio::time::Instant) -> bool {
        if written != self.written {
            self.written = written;
            self.since = now;
        }
        now.duration_since(self.since) >= QUIET_CEILING
    }
}

pub(super) struct Denied {
    events: Vec<String>,
    budget: usize,
    full: bool,
}
impl Default for Denied {
    fn default() -> Self {
        Self {
            events: Vec::new(),
            budget: DENIED_BYTES,
            full: false,
        }
    }
}
impl Denied {
    pub(super) fn push(&mut self, text: &str) {
        if self.full {
            return;
        }
        if text.len() > self.budget {
            self.full = true;
            self.events.push(DENIED_TRUNCATED.into());
            return;
        }
        self.budget -= text.len();
        self.events.push(text.to_owned());
    }
    pub(super) fn events(&self) -> &[String] {
        &self.events
    }
}

pub(super) struct TurnOutput<'a> {
    stream: ExecStream<'a>,
    last: String,
    diagnostic: Option<String>,
    denied: Denied,
}

impl<'a> TurnOutput<'a> {
    pub(super) fn new(
        runtime: &'a (dyn Runtime + Sync),
        session: &str,
        runner: Option<&RunnerLaunch>,
    ) -> Self {
        Self {
            stream: ExecStream::new(runtime, session, runner),
            last: String::new(),
            diagnostic: None,
            denied: Denied::default(),
        }
    }

    pub(super) fn observe(&mut self, line: &str) -> Option<String> {
        let event = match self.stream.observe(line) {
            Ok(event) => event?,
            Err(failure) => {
                self.diagnostic = Some(failure.message);
                return None;
            }
        };
        self.record(&event.kind, event.text);
        if let Some((kind, text)) = event.outcome {
            self.record(kind, text);
        }
        event.session_id
    }

    fn record(&mut self, kind: &str, text: String) {
        match kind {
            "denied" => return self.denied.push(&text),
            "error" => {
                self.diagnostic = Some(text);
                return;
            }
            "done" => self.diagnostic = None,
            "message" => (),
            _ => return,
        }
        if !text.is_empty() {
            self.last = text;
        }
    }

    pub(super) fn receipt(&self, status: i32, mut result: Value) -> Value {
        let (exit, tokens) = self.stream.finish(status);
        result["exit"] = json!(exit);
        if let Some(tokens) = tokens {
            result["tokens"] = json!(tokens);
        }
        result["denied"] = json!(self.denied.events());
        let message = self.message().trim_end();
        let fits = |value: &Value| {
            serde_json::to_vec(value).is_ok_and(|bytes| bytes.len() <= steps::RESULT_LIMIT)
        };
        if !self.denied.full && message.len() <= steps::RESULT_LIMIT {
            result["last_message"] = json!(message);
            if fits(&result) {
                return result;
            }
        }
        result["truncated"] = json!(true);
        if exit == 0 {
            result["exit"] = json!(1);
        }
        let prefix = &message[..message.floor_char_boundary(4096)];
        result["last_message"] = json!(format!(
            "Runner output truncated at the recording limit.\n{prefix}"
        ));
        if !fits(&result) {
            result["denied"] = json!([DENIED_TRUNCATED]);
        }
        result
    }

    fn message(&self) -> &str {
        self.diagnostic.as_deref().unwrap_or(&self.last)
    }
}

pub(super) fn active_framework(service: &Service, unit: &Unit) -> Result<Framework, ErrorRecord> {
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?;
    let raw = units::raw_config(&service.home)?;
    let loader = crate::framework_builtin::loader(&service.home, &raw, false);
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
    read_prompt(&path, airship_protocol::ipc::bulk::TEXT_LIMIT)
}
fn launch_input(
    service: &Service,
    unit: &Unit,
    framework: &Framework,
    invocation: &Invocation,
    runner: &engine_units::Runner,
    resumed: bool,
) -> Result<airship_engine::runtimes::LaunchSpec, ErrorRecord> {
    let role = runner.specification["role"].as_str().unwrap_or_default();
    let policy = &framework.document["roles"][role]["permissions"]["allow"];
    let allowed = policy["access"].as_str().unwrap_or("read");
    let access = option(invocation, "access").unwrap_or(allowed);
    if !matches!(access, "read" | "write") || access == "write" && allowed != "write" {
        return Err(error("role_refused", "exec access exceeds the runner role"));
    }
    let mut input = unit.spec.launch.clone();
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
    let context = units::briefs::context(service, framework, &unit.spec, &unit.name)?;
    let render_failure =
        |failure: airship_engine::framework::Failure| error(&failure.code, failure.message);
    input.extra_dirs = policy["write_dirs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|value| {
            airship_engine::framework::render(value, &context)
                .map(|path| Path::new(&unit.spec.cwd).join(path).display().to_string())
        })
        .collect::<Result<_, _>>()
        .map_err(render_failure)?;
    let brief = engine_units::brief::lane(framework, role, &context).map_err(render_failure)?;
    input.brief = Some(brief.system).filter(|text| !text.is_empty());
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
    input.prompt = Some(format!("{}\n\n{HEADLESS}\n\n{supplied}", brief.task));
    Ok(input)
}
pub(super) fn durable(path: &Path, bytes: &[u8]) -> Result<(), ErrorRecord> {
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
        let _ = observations::request_input_observation(service, current);
        if let Some(context) = &service.units {
            let _ = context.observers.transcripts.send(current.id.clone());
        }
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
pub(super) async fn stage(
    service: &Service,
    unit: &Unit,
    step: &Step,
    plan: LaunchPlan,
    runner: Option<RunnerLaunch>,
) -> Result<Step, ErrorRecord> {
    runtime_cmds::released(service, &step.runtime).await?;
    let launcher = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "unit context unavailable"))?
        .launcher
        .clone();
    let unit = unit.clone();
    let step = step.clone();
    tokio::task::spawn_blocking(move || {
        let staged = step_exec::stage(&launcher, &unit, step, plan, runner)?;
        step_exec::spawn(&launcher, &unit, &staged)
    })
    .await
    .map_err(|failure| error("internal", failure.to_string()))?
    .map_err(step_error)
}
pub(super) async fn finish_execution(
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
    let _ = observations::request_input_observation(service, unit);
    Ok(result)
}
pub(super) async fn exec(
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
    if key == "_finish" {
        return Err(error("invalid_value", "reserved runner completion key"));
    }
    let saved = read(service, unit, key).await?;
    let origin = option(invocation, "recover_only");
    if let Some(launch) = origin
        && (flag(invocation, "again")
            || !saved
                .as_ref()
                .is_some_and(|step| step.can_recover_turn(launch)))
    {
        return Err(error(
            "busy",
            "Cannot verify the original structured runner attempt",
        ));
    }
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
        unit.spec.resolve_provider(
            &raw,
            &service.host,
            runtime_name,
            option(invocation, "provider"),
        )
    };
    let adapter = runtime.read_adapter();
    let resumed = saved
        .as_ref()
        .is_some_and(|step| adapter.resuming_runner(step));
    let runner = unit
        .spec
        .runner
        .as_ref()
        .ok_or_else(|| error("exec_outside_runner", "unit has no runner"))?;
    let settings = &runner.specification["settings"];
    let again = flag(invocation, "again");
    if again {
        adapter
            .check_runner_retry(settings, saved.as_ref())
            .map_err(launch_error)?;
    }
    let mut input = launch_input(service, unit, &framework, invocation, runner, resumed)?;
    input.provider = if let Some(id) = &provider {
        let config = airship_engine::config::document::Document::load(&service.home)?.resolved(
            Some(&service.host),
            "",
            &service.home,
        )?;
        let selected = airship_engine::runtimes::providers::configured(&config)?
            .remove(id)
            .ok_or_else(|| error("provider_not_found", "provider metadata is not configured"))?;
        airship_engine::runtimes::providers::require_support(adapter, &selected)?;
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
                again,
            },
        )
        .await?
    };
    admit(caller, unit, &step, RunnerRoute::Exec { key })?;
    let ended = step_exec::ended(&step);
    if step.phase == "running"
        && !ended
        && step
            .execution
            .as_ref()
            .is_none_or(|execution| execution.stopped)
    {
        step = transition(service, caller, &step, "unfinished", None).await?;
    }
    let resume_effect = resumed
        && !ended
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
    let prepared = if !ended
        && step
            .execution
            .as_ref()
            .is_none_or(|execution| execution.stopped || execution.pending())
    {
        let launch = adapter
            .prepare_runner(&mut input, settings, again, &step, |argv| async move {
                runtime_cmds::probe_argv(
                    service,
                    argv,
                    adapter,
                    "runner",
                    Some(Path::new(&unit.spec.cwd)),
                )
                .await
                .ok()
                .filter(|output| output.exit == Some(0))
                .map(|output| output.stdout)
            })
            .await
            .map_err(launch_error)?;
        if origin.is_some() && input.recovery_turn.is_none() {
            return Err(error("busy", "Recovery cannot start a new turn"));
        }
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
        Some((plan, launch))
    } else {
        None
    };
    if step.phase == "intent" || step.phase == "unfinished" {
        step = transition(service, caller, &step, "running", None).await?;
    }
    if let Some((plan, launch)) = prepared {
        stage(service, unit, &step, plan, Some(launch)).await?;
    }
    let mut shutdown = service.stop.subscribe();
    let mut tail = step_exec::Tail::default();
    let mut turn = None;
    let mut current = String::new();
    let mut quiet = Quiet::new(tokio::time::Instant::now());
    let mut bound = unit.session_id.is_some();
    let mut pause = Duration::from_millis(50);
    loop {
        let saved = read(service, unit, key)
            .await?
            .ok_or_else(|| error("busy", "runner step disappeared"))?;
        if saved.launch_id != unit.launch_id
            || origin.is_some_and(|launch| !saved.can_recover_turn(launch))
        {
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
        if execution.stopped && !step_exec::ended(&step) {
            return Err(error(
                "not_running",
                "runner step was stopped; restart the runner to resume its session",
            ));
        }
        if execution.id != current {
            current.clone_from(&execution.id);
            turn = None;
            quiet = Quiet::new(tokio::time::Instant::now());
        }
        let output = turn.get_or_insert_with(|| {
            TurnOutput::new(runtime.as_ref(), &step.session_id, step.runner.as_ref())
        });
        let exit = step_exec::exit(&step).map_err(step_error)?;
        loop {
            let (lines, more) = tail.lines(&step, exit.is_some()).map_err(step_error)?;
            for line in lines {
                if let Some(session) = output.observe(&line) {
                    if !step.session_id.is_empty() && step.session_id != session {
                        return Err(error(
                            "exec_outside_runner",
                            "runtime reported a different native session",
                        ));
                    }
                    if step.session_id.is_empty() || !bound {
                        step = bind(service, caller, unit, &step, session).await?;
                        bound = true;
                    }
                }
            }
            if !more {
                break;
            }
            tokio::task::yield_now().await;
        }
        let silent =
            exit.is_none() && quiet.expired(step_exec::written(&step), tokio::time::Instant::now());
        if silent {
            output.diagnostic = Some(format!(
                "The runtime wrote nothing for {} minutes, so the turn was stopped. {}",
                QUIET_CEILING.as_secs() / 60,
                output.message()
            ));
        }
        if let Some(exit) = exit.or(silent.then_some(124)) {
            if step.session_id.is_empty() && !silent {
                return Err(error(
                    "busy",
                    "runtime ended before native session evidence; the pending key remains fenced",
                ));
            }
            let result = output.receipt(
                exit,
                json!({"key":key,"runtime":step.runtime,
                "session_id":step.session_id,"timed_out":silent,"resumed":resumed}),
            );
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
        tokio::select! {_=tokio::time::sleep(pause)=>{},_=shutdown.changed()=>return Err(error("service_unavailable","service stopped; retry the same runner key to reconcile its native session"))}
        pause = (pause + pause / 4).min(POLL_CEILING);
    }
}
