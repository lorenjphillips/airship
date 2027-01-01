use super::*;
use airship_engine::runtimes::accounts::{self, Registry};

const RUNTIME_FACTS: Duration = Duration::from_secs(10);
const REMOTE_SIGN_IN_FACTS: Duration = Duration::from_secs(5);

fn confirmed(rechecked: Option<&Value>, read: &Value) -> Value {
    match rechecked.map(|status| &status["logged_in"]) {
        Some(Value::Bool(signed_in)) => json!(signed_in),
        Some(_) if *read == false => json!(false),
        _ => Value::Null,
    }
}

pub(super) async fn runtime_facts(
    service: &Service,
    caller: &mut VerifiedCaller,
    invocation: &Invocation,
    saved: &airship_engine::units::Unit,
    selected: &str,
) -> Result<Value, ErrorRecord> {
    let runtime = &saved.spec.runtime;
    let fresh = flag(invocation, "fresh");
    let deadline = tokio::time::Instant::now() + RUNTIME_FACTS;
    let account = Some(accounts::of(runtime, &saved.spec.launch.env))
        .filter(|id| selected == saved.host && *id != accounts::of(runtime, &BTreeMap::new()));
    let recheck = !fresh && account.is_none() && !invocation.options.contains_key("fan_out");
    let rechecked = if recheck {
        let limit = if selected == service.host {
            RUNTIME_FACTS
        } else {
            REMOTE_SIGN_IN_FACTS
        };
        let command = CommandId::RuntimesSignInStatus;
        let request = async {
            let mut status =
                async |args| destination_facts(service, caller, selected, command, args).await;
            match status(json!({"runtime":runtime,"account":"default"})).await {
                Err(e)
                    if selected != service.host
                        && e.code == "bad_args"
                        && e.message == "unknown command argument" =>
                {
                    status(json!({"runtime":runtime})).await
                }
                result => result,
            }
        };
        tokio::time::timeout(limit, Box::pin(request))
            .await
            .ok()
            .and_then(Result::ok)
    } else {
        None
    };
    let request = Box::pin(destination_facts(
        service,
        caller,
        selected,
        CommandId::ModelsLs,
        json!({"runtime":runtime,"all":true,"refresh":fresh}),
    ));
    let mut facts = if selected == service.host {
        request.await?
    } else {
        tokio::time::timeout_at(deadline, request)
            .await
            .map_err(|_| error("unreachable", "destination move facts timed out"))??
    };
    if let Some(row) = facts
        .pointer_mut("/hosts/0/runtimes")
        .and_then(|runtimes| runtimes.get_mut(runtime))
        .filter(|row| row.is_object())
    {
        if let Some(id) = account {
            row["logged_in"] = json!(account_state(service, runtime, &id).await);
            row["account"] = json!(id);
        } else if recheck {
            row["logged_in"] = confirmed(rechecked.as_ref(), &row["logged_in"]);
        }
    }
    Ok(facts)
}

async fn account_state(service: &Service, runtime: &str, id: &str) -> Option<bool> {
    let registry = Registry::load(&service.home).ok()?;
    let account = registry.get(id).ok()?;
    let adapter = service.units.as_ref()?.read_adapters.get(runtime)?;
    super::super::runtime_cmds::account_sign_in(service, *adapter, account, true).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_completed_check_confirms_a_saved_sign_in() {
        let answer = |logged_in: Value| json!({"logged_in":logged_in});
        for (rechecked, read, expected) in [
            (None, json!(true), Value::Null),
            (Some(answer(Value::Null)), json!(true), Value::Null),
            (Some(answer(Value::Null)), json!(false), json!(false)),
            (Some(answer(json!(false))), json!(true), json!(false)),
            (Some(answer(json!(true))), json!(true), json!(true)),
        ] {
            assert_eq!(confirmed(rechecked.as_ref(), &read), expected);
        }
    }
}
