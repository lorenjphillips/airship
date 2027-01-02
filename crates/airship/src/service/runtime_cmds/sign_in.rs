use super::*;
use airship_engine::{
    host::probe::Spec,
    runtimes::{
        accounts::{Account, Registry},
        signin,
    },
};

enum SignInInput {
    Code(String),
    Cancel,
}
struct SignInWorker {
    input: tokio::sync::mpsc::Sender<SignInInput>,
    progress: signin::Progress,
}

fn sign_in_workers() -> &'static tokio::sync::Mutex<BTreeMap<String, SignInWorker>> {
    static WORKERS: std::sync::OnceLock<tokio::sync::Mutex<BTreeMap<String, SignInWorker>>> =
        std::sync::OnceLock::new();
    WORKERS.get_or_init(|| tokio::sync::Mutex::new(BTreeMap::new()))
}
async fn sign_in_request(
    writer: &Writer,
    request: signin::Request,
) -> Result<signin::Reply, ErrorRecord> {
    match writer
        .submit(DbRequest::SignIn(request))
        .await
        .map_err(storage_error)?
    {
        DbReply::SignIn(reply) => {
            let mut reply = reply?;
            let attempt = match &mut reply {
                signin::Reply::Attempt(attempt) => attempt.as_mut(),
                signin::Reply::Began { attempt, .. } => Some(attempt),
            };
            if let Some(attempt) = attempt.filter(|attempt| attempt.state == "waiting")
                && let Some(worker) = sign_in_workers().lock().await.get(&worker_key(attempt))
            {
                attempt.progress.url.clone_from(&worker.progress.url);
                attempt
                    .progress
                    .device_code
                    .clone_from(&worker.progress.device_code);
            }
            Ok(reply)
        }
        _ => Err(error("internal", "unexpected sign-in writer reply")),
    }
}
pub(super) async fn current_attempt(
    writer: &Writer,
    account: &str,
) -> Result<Option<signin::Attempt>, ErrorRecord> {
    match sign_in_request(writer, signin::Request::Read(account.into())).await? {
        signin::Reply::Attempt(attempt) => Ok(attempt),
        _ => Err(error("internal", "unexpected sign-in attempt reply")),
    }
}
fn worker_key(attempt: &signin::Attempt) -> String {
    format!("{}:{}", attempt.generation, attempt.id)
}
struct SignInJob {
    writer: Arc<Writer>,
    launcher: airship_engine::units::Launcher,
    executable: PathBuf,
    adapter: ReadAdapter,
    account: Account,
    attempt: signin::Attempt,
    spec: Spec,
}
impl SignInJob {
    async fn run(
        &self,
        mut input: tokio::sync::mpsc::Receiver<SignInInput>,
    ) -> Result<(), ErrorRecord> {
        use airship_engine::host::probe::{Event, Helper};
        let launcher = &self.launcher;
        let server = launcher.server.clone();
        let mut helper = Helper::open_login(server, &launcher.paths, &self.executable)
            .await
            .map_err(|_| {
                error(
                    "sign_in_unsupported",
                    "managed sign-in context is unavailable",
                )
            })?;
        let root = storage::LaunchRoot::from_managed(
            &ManagedRoot {
                process: helper.process().clone(),
                unit_id: self.attempt.id.clone(),
                launch_id: self.attempt.id.clone(),
                restrictions: Default::default(),
                known_descendants: Vec::new(),
            },
            0,
            now(),
        );
        let claimed = sign_in_request(
            &self.writer,
            signin::Request::Claim {
                account: self.account.id.clone(),
                attempt: self.attempt.id.clone(),
                helper: root,
                pane: helper.pane().into(),
            },
        )
        .await;
        if claimed.is_err() {
            let _ = helper.finish().await;
            return claimed.map(|_| ());
        }
        let account_spec = |login| {
            self.adapter
                .account_probe(self.spec.clone(), &self.account, login)
        };
        let spec = Spec {
            timeout_ms: self
                .attempt
                .expires_at
                .saturating_sub(now())
                .saturating_mul(1000)
                .clamp(1, 600000),
            ..account_spec(true)
        };
        let outcome = async {
            helper
                .begin(&spec)
                .await
                .map_err(|_| error("sign_in_changed", "native sign-in helper failed"))?;
            let mut output = Vec::new();
            let mut progress = signin::Progress::default();
            loop {
                while let Ok(control) = input.try_recv() {
                    match control {
                        SignInInput::Code(code) => helper.code(code).await.map_err(|_| {
                            error("sign_in_changed", "native sign-in input outcome is unknown")
                        })?,
                        SignInInput::Cancel => helper.cancel().await.map_err(|_| {
                            error(
                                "sign_in_changed",
                                "native sign-in cancellation is unconfirmed",
                            )
                        })?,
                    }
                }
                match tokio::time::timeout(Duration::from_millis(100), helper.next()).await {
                    Err(_) => continue,
                    Ok(Err(_)) => {
                        return Err(error(
                            "sign_in_changed",
                            "native sign-in helper ended without a completion receipt",
                        ));
                    }
                    Ok(Ok(Event::Output { stdout, stderr })) => {
                        output.extend(stdout);
                        output.extend(stderr);
                        let parsed = signin::progress(self.adapter, &output);
                        if parsed != progress && parsed.url.is_some() {
                            progress = parsed.clone();
                            if let Some(worker) = sign_in_workers()
                                .lock()
                                .await
                                .get_mut(&worker_key(&self.attempt))
                            {
                                worker.progress = progress.clone();
                            }
                            sign_in_request(
                                &self.writer,
                                signin::Request::Progress {
                                    account: self.account.id.clone(),
                                    attempt: self.attempt.id.clone(),
                                    progress: signin::Progress {
                                        manual_code: parsed.manual_code,
                                        input_required: parsed.input_required,
                                        ..Default::default()
                                    },
                                },
                            )
                            .await?;
                        }
                    }
                    Ok(Ok(Event::Complete { exit, timed_out })) => {
                        return Ok(exit == Some(0) && !timed_out);
                    }
                }
            }
        }
        .await;
        let confirmed = if matches!(outcome, Ok(true)) && now() < self.attempt.expires_at {
            let spec = account_spec(false);
            run_probe(launcher, &self.executable, self.adapter, "status", spec)
                .await
                .is_ok_and(|output| {
                    signin::status(self.adapter, output.exit, &output.stdout, &output.stderr)
                        == Some(true)
                })
        } else {
            false
        };
        let cleaned = helper.finish().await.is_ok();
        let current = current_attempt(&self.writer, &self.account.id).await?;
        let cancelling = current
            .as_ref()
            .is_some_and(|attempt| attempt.id == self.attempt.id && attempt.cancel_requested);
        let state = if cancelling && cleaned {
            "cancelled"
        } else if now() >= self.attempt.expires_at {
            "expired"
        } else if confirmed && cleaned {
            "signed_in"
        } else {
            "failed"
        };
        sign_in_request(
            &self.writer,
            signin::Request::Complete {
                account: self.account.id.clone(),
                attempt: self.attempt.id.clone(),
                state: state.into(),
            },
        )
        .await?;
        if state == "signed_in" {
            runtime_cache_writer(&self.writer, format!("account:{}", self.account.id)).await?;
            if self.account.home.is_none() {
                runtime_cache_writer(&self.writer, format!("tools:{}", self.account.runtime))
                    .await?;
            }
        }
        Ok(())
    }
}
async fn runtime_cache_writer(writer: &Writer, key: String) -> Result<(), ErrorRecord> {
    writer
        .submit(DbRequest::RuntimeCache(roster::CacheRequest::Put {
            key,
            version: String::new(),
            data: Value::Null,
        }))
        .await
        .map_err(storage_error)?;
    Ok(())
}
async fn launch_sign_in(
    service: &Service,
    adapter: ReadAdapter,
    attempt: signin::Attempt,
    account: Account,
    spec: Spec,
) -> Result<(), ErrorRecord> {
    let (launcher, executable) = probe_context(service)?;
    let worker_key = worker_key(&attempt);
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    let mut workers = sign_in_workers().lock().await;
    if workers.contains_key(&worker_key) {
        return Ok(());
    }
    workers.insert(
        worker_key.clone(),
        SignInWorker {
            input: tx,
            progress: Default::default(),
        },
    );
    drop(workers);
    let job = SignInJob {
        writer: service.writer.clone(),
        launcher: launcher.clone(),
        executable,
        adapter,
        account,
        attempt,
        spec,
    };
    service
        .jobs
        .spawn(async move {
            if job.run(rx).await.is_err() {
                let _ = sign_in_request(
                    &job.writer,
                    signin::Request::Complete {
                        account: job.account.id.clone(),
                        attempt: job.attempt.id.clone(),
                        state: "failed".into(),
                    },
                )
                .await;
            }
            sign_in_workers().lock().await.remove(&worker_key);
        })
        .await;
    Ok(())
}
async fn worker_input(attempt: &signin::Attempt) -> Option<tokio::sync::mpsc::Sender<SignInInput>> {
    sign_in_workers()
        .lock()
        .await
        .get(&worker_key(attempt))
        .map(|worker| worker.input.clone())
}

pub(super) async fn cancel_attempt(
    service: &Service,
    account: &str,
    id: &str,
    wait: bool,
) -> Result<signin::Attempt, ErrorRecord> {
    let request = signin::Request::Cancel {
        account: account.into(),
        attempt: id.into(),
    };
    let signin::Reply::Attempt(Some(attempt)) = sign_in_request(&service.writer, request).await?
    else {
        return Err(error("sign_in_changed", "sign-in attempt changed"));
    };
    if !attempt.active() {
        return Ok(attempt);
    }
    let unconfirmed = || error("sign_in_changed", "sign-in cancellation is unconfirmed");
    if let Some(sender) = worker_input(&attempt).await {
        if wait {
            tokio::time::timeout(Duration::from_secs(8), async {
                let _ = sender.send(SignInInput::Cancel).await;
                sender.closed().await;
            })
            .await
            .map_err(|_| unconfirmed())?;
        } else {
            sender
                .try_send(SignInInput::Cancel)
                .map_err(|_| unconfirmed())?;
        }
    } else {
        let process = attempt
            .helper
            .as_ref()
            .map(storage::LaunchRoot::managed)
            .transpose()
            .map_err(storage_error)?
            .map(|root| root.process);
        if let Some(process) = process {
            let context = service.units.as_ref().ok_or_else(unconfirmed)?;
            context
                .launcher
                .server
                .on_blocking_pool(move |server| server.confirm_stopped_tree(&process))
                .await
                .map_err(|cause| {
                    if cause.unproven() {
                        error("sign_in_changed", cause.to_string())
                    } else {
                        unconfirmed()
                    }
                })?;
        }
        sign_in_request(
            &service.writer,
            signin::Request::Complete {
                account: account.into(),
                attempt: id.into(),
                state: "cancelled".into(),
            },
        )
        .await?;
    }
    if wait {
        return current_attempt(&service.writer, account)
            .await?
            .filter(|current| current.id == id && current.state == "cancelled")
            .ok_or_else(unconfirmed);
    }
    Ok(attempt)
}

pub async fn sign_in(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    let runtime = text(invocation, "runtime");
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "runtime context is unavailable"))?;
    let registry = Registry::load(&service.home)
        .map_err(|e| error(&e.code, e.message))?
        .with_runtimes([runtime]);
    let account = registry
        .select(
            runtime,
            invocation.arguments.get("account").and_then(Value::as_str),
        )
        .map_err(|e| error("unknown_account", e.message))?;
    let status = invocation.command == CommandId::RuntimesSignInStatus;
    let fan_out = invocation.options.contains_key("fan_out");
    let native = context.runtimes.get(runtime);
    let (Some(&adapter), Some(native)) = (context.read_adapters.get(runtime), native) else {
        if fan_out {
            return Ok((signin::public_state(&account.id, None, false, None), None));
        }
        return Err(error("runtime_not_installed", "runtime is unavailable"));
    };
    if !status {
        caller
            .require_verified()
            .map_err(|failure| error(failure.code(), failure.to_string()))?;
        if caller.restrictions().read_only {
            return Err(error(
                "operator_only",
                "read-only callers cannot start sign-in",
            ));
        }
        if invocation.command == CommandId::InternalSignIn {
            external(caller)?;
        }
        if dry_run(invocation) {
            return Ok((
                json!({"runtime":runtime,"account":account.id,"dry_run":true}),
                None,
            ));
        }
        super::sign_out::available(context, &account.id)?;
    }
    let probe = |kind| probe_argv(service, native.probe_argv(kind), adapter, kind, None);
    if status || fan_out {
        let (version, identity) = tokio::join!(
            probe("version"),
            accounts::probed(service, adapter, account, true, fan_out)
        );
        let installed = version?.exit != Some(127);
        let identity = identity?;
        let logged_in = identity.signed_in;
        let attempt = current_attempt(&service.writer, &account.id).await?;
        let active = attempt.as_ref().is_some_and(signin::Attempt::active);
        if status || !installed || logged_in != Some(false) || active {
            let mut result =
                signin::public_state(&account.id, attempt.as_ref(), installed, logged_in);
            if !status && installed && logged_in.is_none() && !active {
                result["state"] = json!("unknown");
            }
            result["email"] = json!(identity.email);
            return Ok((result, None));
        }
    }
    let code = invocation.arguments.get("code").and_then(Value::as_str);
    let cancel = flag(invocation, "cancel");
    let attempt_id = text(invocation, "attempt");
    if code.is_some() || cancel {
        if attempt_id.is_empty() {
            return Err(error("bad_args", "sign-in input requires --attempt"));
        }
        if code.is_some_and(|code| {
            code.is_empty() || code.len() > 8192 || code.chars().any(char::is_control)
        }) {
            return Err(error("bad_args", "invalid sign-in code"));
        }
        if cancel {
            let attempt = cancel_attempt(service, &account.id, attempt_id, false).await?;
            return Ok((attempt.public(true, None), None));
        }
        let request = signin::Request::Submit {
            account: account.id.clone(),
            attempt: attempt_id.into(),
        };
        let signin::Reply::Attempt(Some(attempt)) =
            sign_in_request(&service.writer, request).await?
        else {
            return Err(error("sign_in_changed", "sign-in attempt changed"));
        };
        let sender = worker_input(&attempt).await.ok_or_else(|| {
            error(
                "sign_in_changed",
                "sign-in helper is unavailable; submission will not replay",
            )
        })?;
        sender
            .try_send(SignInInput::Code(code.unwrap_or_default().into()))
            .map_err(|_| {
                error(
                    "sign_in_changed",
                    "sign-in input delivery is unconfirmed; inspect status",
                )
            })?;
        return Ok((attempt.public(true, None), None));
    }
    if !fan_out && probe("version").await?.exit == Some(127) {
        return Err(error("runtime_not_installed", "runtime is not installed"));
    }
    if let Some(flag) = adapter.login_flag() {
        let help = probe("login-help").await;
        if !help.is_ok_and(|output| signin::supports(&output, flag)) {
            return Err(error(
                "sign_in_unsupported",
                "native sign-in is unavailable; use the runtime's terminal login",
            ));
        }
    }
    let spec = probe_spec(
        native.probe_argv("status"),
        adapter,
        "status",
        &service.home,
    );
    let _gate = context.gate.lock().await;
    super::sign_out::available(context, &account.id)?;
    if invocation.command == CommandId::InternalSignIn {
        let attempt = current_attempt(&service.writer, &account.id)
            .await?
            .filter(|attempt| attempt.id == attempt_id && attempt.active())
            .ok_or_else(|| error("sign_in_changed", "sign-in attempt changed"))?;
        if attempt.helper.is_none() {
            launch_sign_in(service, adapter, attempt.clone(), account.clone(), spec).await?;
        }
        return Ok((attempt.public(true, None), None));
    }
    if !attempt_id.is_empty() {
        return Err(error("bad_args", "--attempt requires --code or --cancel"));
    }
    let key = key.ok_or_else(|| error("bad_args", "sign-in requires a request key"))?;
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(storage_error)?
        .at_policy(framework::policy(service).await?);
    let signin::Reply::Began { attempt, created } = sign_in_request(
        &service.writer,
        signin::Request::Begin {
            authorization,
            generation: service.generation.clone(),
            key: RequestKey {
                random: if fan_out {
                    airship_engine::units::session_ops::child_key(&key.random, &service.host)
                } else {
                    key.random
                },
                issued_at: key.issued_at,
            },
            account: account.id.clone(),
        },
    )
    .await?
    else {
        return Err(error("internal", "unexpected sign-in begin reply"));
    };
    if created {
        launch_sign_in(service, adapter, attempt.clone(), account.clone(), spec).await?;
    }
    Ok((attempt.public(true, None), None))
}
