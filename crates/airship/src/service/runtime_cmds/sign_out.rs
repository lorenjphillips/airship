use super::*;
use airship_engine::runtimes::{
    accounts::{self as engine_accounts, Registry},
    signout::{self, NativeExit, Outcome, State},
};

async fn record(
    service: &Service,
    request: signout::Request,
) -> Result<Option<Outcome>, ErrorRecord> {
    match service
        .writer
        .submit(DbRequest::SignOut(request))
        .await
        .map_err(storage_error)?
    {
        DbReply::SignOut(outcome) => Ok(outcome),
        _ => Err(error("internal", "unexpected sign-out reply")),
    }
}

fn reply(service: &Service, runtime: &str, account: &str, outcome: Outcome) -> DispatchResult {
    let report = json!({"hosts":[{"host":service.host,"runtime":runtime,"account":account,"state":outcome.state,"native_exit":outcome.native_exit}]});
    let code = match outcome.state {
        State::SignedOut => return Ok((report, None)),
        State::Failed => "sign_out_failed",
        State::Unknown => "sign_out_unconfirmed",
        State::NotInstalled => "runtime_not_installed",
    };
    let mut failure = error(
        code,
        match outcome.state {
            State::Failed => "native status still reports signed in",
            State::NotInstalled => "runtime is not installed",
            _ => "native status could not verify sign-out",
        },
    );
    failure.details = json!({"report":report});
    Err(failure)
}

pub(super) async fn sign_out(
    service: &Service,
    caller: &VerifiedCaller,
    invocation: &Invocation,
    key: Option<airship_protocol::ipc::RequestKey>,
) -> DispatchResult {
    external(caller)?;
    if caller.restrictions().read_only {
        return Err(error(
            "operator_only",
            "read-only callers cannot sign accounts out",
        ));
    }
    let context = service
        .units
        .as_ref()
        .ok_or_else(|| error("internal", "runtime context is unavailable"))?;
    let _guard = context.gate.lock().await;
    let registry = Registry::load(&service.home)
        .map_err(|failure| error(&failure.code, failure.message))?
        .with_runtimes(context.read_adapters.keys().map(String::as_str));
    let account = registry
        .get(text(invocation, "id"))
        .map_err(|_| error("unknown_account", "account is unknown on this host"))?;
    let adapter = *context
        .read_adapters
        .get(&account.runtime)
        .ok_or_else(|| error("runtime_not_installed", "runtime adapter is unavailable"))?;
    let native = context
        .runtimes
        .get(&account.runtime)
        .ok_or_else(|| error("runtime_not_installed", "runtime adapter is unavailable"))?;
    if !flag(invocation, "force") {
        let snapshot = units::snapshot(service).await?;
        let users: Vec<_> = snapshot
            .units
            .iter()
            .filter(|unit| {
                let starting = snapshot.jobs.iter().any(|job| {
                    job.unit == unit.id
                        && matches!(job.command.as_str(), "start" | "restart")
                        && !matches!(job.phase.as_str(), "finished" | "cancelled")
                });
                unit.closed.is_none()
                    && (unit.phase != "stopped" || starting)
                    && !airship_engine::units::plain::is_plain(&unit.spec)
                    && unit.spec.runtime == account.runtime
                    && engine_accounts::of(&unit.spec.runtime, &unit.spec.launch.env) == account.id
            })
            .map(|unit| unit.name.clone())
            .collect();
        if !users.is_empty() {
            let mut failure = error("busy", format!("account is used by {}", users.join(", ")));
            failure.details = json!({"units":users});
            return Err(failure);
        }
    }
    let key = key.ok_or_else(|| error("bad_args", "sign-out requires a request key"))?;
    let authorization = Authorization::for_caller(caller, false, None)
        .map_err(storage_error)?
        .at_policy(framework::policy(service).await?);
    let request = |outcome| signout::Request {
        authorization: authorization.clone(),
        key: RequestKey {
            random: key.random.clone(),
            issued_at: key.issued_at,
        },
        account: account.id.clone(),
        outcome,
    };
    if let Some(outcome) = record(service, request(None)).await? {
        return reply(service, &account.runtime, &account.id, outcome);
    }
    let (launcher, executable) = probe_context(service)?;
    let spec = adapter.sign_out_probe(
        probe_spec(
            native.probe_argv("status"),
            adapter,
            "logout",
            &service.home,
        ),
        account,
    );
    let native_exit = logout(launcher, &executable, spec).await;
    let fan_out = invocation.options.contains_key("fan_out");
    let identity = accounts::probed(service, adapter, account, true, fan_out)
        .await
        .unwrap_or_default();
    let state = match identity.signed_in {
        Some(false) => State::SignedOut,
        Some(true) => State::Failed,
        None if native_exit == NativeExit::NotInstalled => State::NotInstalled,
        None => State::Unknown,
    };
    let outcome = Outcome { state, native_exit };
    record(service, request(Some(outcome.clone()))).await?;
    reply(service, &account.runtime, &account.id, outcome)
}

async fn logout(
    launcher: &airship_engine::units::Launcher,
    executable: &Path,
    spec: airship_engine::host::probe::Spec,
) -> NativeExit {
    use airship_engine::host::probe::{Event, Helper};
    let Ok(mut helper) = Helper::open(launcher.server.clone(), &launcher.paths, executable).await
    else {
        return NativeExit::Unavailable;
    };
    let outcome = async {
        helper.begin(&spec).await?;
        loop {
            if let Event::Complete { exit, timed_out } = helper.next().await? {
                return Ok::<_, std::io::Error>(if timed_out {
                    NativeExit::TimedOut
                } else {
                    match exit {
                        Some(0) => NativeExit::Success,
                        Some(127) => NativeExit::NotInstalled,
                        Some(_) => NativeExit::Failure,
                        None => NativeExit::Signalled,
                    }
                });
            }
        }
    }
    .await;
    if helper.finish().await.is_err() {
        return NativeExit::Unavailable;
    }
    outcome.unwrap_or(NativeExit::Unavailable)
}
