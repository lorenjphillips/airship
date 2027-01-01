use super::*;
use airship_engine::{
    runtimes::{
        accounts::{self as engine_accounts, Registry},
        signout::{self, NativeExit, Outcome, State},
    },
    units::{Spec, plain},
};
use airship_protocol::public::Warning;
use std::collections::BTreeSet;

struct Block<'a> {
    context: &'a units::Context,
    account: &'a str,
}

fn blocked(account: &str) -> ErrorRecord {
    error("busy", format!("{account} is signing out on this host"))
}

impl<'a> Block<'a> {
    fn acquire(context: &'a units::Context, account: &'a str) -> Result<Self, ErrorRecord> {
        if !context
            .signing_out
            .lock()
            .map_err(|_| error("internal", "account lock unavailable"))?
            .insert(account.into())
        {
            return Err(blocked(account));
        }
        Ok(Self { context, account })
    }
}

impl Drop for Block<'_> {
    fn drop(&mut self) {
        self.context
            .signing_out
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(self.account);
    }
}

pub(super) fn available(context: &units::Context, account: &str) -> Result<(), ErrorRecord> {
    if context
        .signing_out
        .lock()
        .map_err(|_| error("internal", "account lock unavailable"))?
        .contains(account)
    {
        return Err(blocked(account));
    }
    Ok(())
}

fn account_id(spec: &Spec) -> Option<String> {
    if !plain::is_plain(spec) {
        return Some(engine_accounts::of(&spec.runtime, &spec.launch.env));
    }
    if spec.tags.get("kind")?.as_str() != "sign-in" {
        return None;
    }
    spec.tags.get("account").cloned()
}

pub(in crate::service) fn launchable(service: &Service, spec: &Spec) -> Result<(), ErrorRecord> {
    update::launchable(spec)?;
    if let Some(context) = &service.units
        && let Some(account) = account_id(spec)
    {
        available(context, &account)?;
    }
    Ok(())
}

pub(in crate::service) fn sign_out_warning(data: &Value) -> Option<Warning> {
    let row = &data["hosts"][0];
    if row["state"] != "signed_out" || row["native_exit"] == "success" {
        return None;
    }
    Some(Warning {
        code: "native_sign_out_failed".into(),
        message: format!(
            "{} on {} reports signed out, but native sign-out did not succeed ({}). The login may still be stored.",
            row["account"].as_str()?,
            row["host"].as_str()?,
            row["native_exit"].as_str()?
        ),
        hint: Some(
            "Check the runtime's login status with the native credential store unlocked.".into(),
        ),
    })
}

async fn users(
    service: &Service,
    context: &units::Context,
    account: &str,
    force: bool,
) -> Result<Vec<String>, ErrorRecord> {
    let snapshot = units::snapshot(service).await?;
    let mut users = Vec::new();
    let mut terminals = Vec::new();
    let starting: BTreeSet<_> = snapshot
        .jobs
        .iter()
        .filter(|job| {
            matches!(job.command.as_str(), "start" | "restart")
                && !matches!(job.phase.as_str(), "finished" | "cancelled")
                && account_id(&job.spec).as_deref() == Some(account)
        })
        .map(|job| &job.unit)
        .collect();
    for unit in snapshot.units.iter().filter(|unit| unit.closed.is_none()) {
        let starting = starting.contains(&unit.id);
        if !starting
            && (unit.phase == "stopped" || account_id(&unit.spec).as_deref() != Some(account))
        {
            continue;
        }
        if plain::is_plain(&unit.spec) {
            if !starting
                && plain::result(&context.launcher.paths, unit)
                    .map_err(storage_error)?
                    .is_some()
            {
                continue;
            }
            terminals.push(unit.id.clone());
        }
        users.push(unit.name.clone());
    }
    if !force && !users.is_empty() {
        let mut failure = error("busy", format!("account is used by {}", users.join(", ")));
        failure.details = json!({"units":users});
        return Err(failure);
    }
    Ok(terminals)
}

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
    caller: &mut VerifiedCaller,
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
    let gate = context.gate.lock().await;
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
    let force = flag(invocation, "force");
    let _block = Block::acquire(context, &account.id)?;
    let terminals = users(service, context, &account.id, force).await?;
    drop(gate);
    let attempt = sign_in::current_attempt(&service.writer, &account.id)
        .await?
        .filter(airship_engine::runtimes::signin::Attempt::active);
    if !force && attempt.is_some() {
        return Err(error(
            "busy",
            format!("{} is signing in on this host", account.id),
        ));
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
    if let Some(attempt) = attempt {
        sign_in::cancel_attempt(service, &account.id, &attempt.id, true).await?;
    }
    for terminal in terminals {
        let stop = units::lanes::targeting(CommandId::Stop, &terminal);
        let child = airship_protocol::ipc::RequestKey {
            random: airship_engine::units::session_ops::child_key(&key.random, &terminal),
            issued_at: key.issued_at,
        };
        let (_, receipt) = units::dispatch(service, caller, &stop, Some(child)).await?;
        accounts::finish(service, receipt).await?;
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
